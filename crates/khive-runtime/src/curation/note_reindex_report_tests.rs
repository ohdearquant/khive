use super::*;
use crate::embedder_registry::EmbedderProvider;
use crate::{NotePatch, RuntimeError};
use khive_db::test_hooks::TestHooks;
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[derive(Clone, Copy)]
enum Fault {
    Provider,
    NonFinite,
    Store,
    Publication,
    None,
}

struct Provider {
    name: &'static str,
    fault: Fault,
    attempts: Arc<AtomicUsize>,
    embed_calls: Arc<AtomicUsize>,
}
struct Service(Fault, Arc<AtomicUsize>);

#[async_trait::async_trait]
impl EmbedderProvider for Provider {
    fn name(&self) -> &str {
        self.name
    }
    fn dimensions(&self) -> usize {
        4
    }
    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if matches!(self.fault, Fault::Provider) {
            return Err(RuntimeError::Internal("injected provider failure".into()));
        }
        Ok(Arc::new(Service(self.fault, self.embed_calls.clone())))
    }
}

#[async_trait::async_trait]
impl EmbeddingService for Service {
    async fn embed(
        &self,
        texts: &[String],
        _model: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        let value = if matches!(self.0, Fault::NonFinite) {
            f32::NAN
        } else {
            0.5
        };
        Ok(texts.iter().map(|_| vec![value; 4]).collect())
    }
    fn supports_model(&self, _model: EmbeddingModel) -> bool {
        true
    }
    fn name(&self) -> &'static str {
        "note-report-fixture"
    }
}

async fn fixture(
    fault: Fault,
) -> (
    KhiveRuntime,
    NamespaceToken,
    Note,
    EmbeddingModelPlan,
    Arc<AtomicUsize>,
) {
    fixture_with_embed_calls(fault, Arc::new(AtomicUsize::new(0))).await
}

async fn fixture_with_embed_calls(
    fault: Fault,
    embed_calls: Arc<AtomicUsize>,
) -> (
    KhiveRuntime,
    NamespaceToken,
    Note,
    EmbeddingModelPlan,
    Arc<AtomicUsize>,
) {
    let runtime = KhiveRuntime::memory().unwrap();
    let token = NamespaceToken::local();
    let attempts = Arc::new(AtomicUsize::new(0));
    for (name, fault) in [("broken", fault), ("healthy", Fault::None)] {
        runtime.register_embedder(Provider {
            name,
            fault,
            attempts: attempts.clone(),
            embed_calls: embed_calls.clone(),
        });
    }
    let note = Note::new("local", "observation", "current note report text");
    runtime
        .notes(&token)
        .unwrap()
        .upsert_note(note.clone())
        .await
        .unwrap();
    let mut plan = EmbeddingModelPlan::capture(&runtime);
    plan.model_names.sort();
    assert_eq!(plan.model_names, vec!["broken", "healthy"]);
    (runtime, token, note, plan, attempts)
}

async fn assert_report(fault: Fault, stage: ReindexModelStage) {
    let (runtime, token, note, plan, attempts) = fixture(fault).await;
    runtime.vectors_for_model(&token, "healthy").unwrap();
    if matches!(fault, Fault::Publication) {
        runtime.vectors_for_model(&token, "broken").unwrap();
    }
    let sql_attempts = Arc::new(AtomicUsize::new(0));
    if matches!(fault, Fault::Store | Fault::Publication) {
        let observed = sql_attempts.clone();
        let writer = runtime.backend().pool().writer().unwrap();
        writer.autocommit(|conn| Ok(conn.test_authorizer(Some(move |context: AuthContext<'_>| {
            let deny = match fault {
                Fault::Store => matches!(context.action, AuthAction::CreateVtable { table_name, .. } if table_name == "vec_broken"),
                Fault::Publication => matches!(context.action, AuthAction::Insert { table_name } if table_name == "vec_broken"),
                _ => false,
            };
            if deny { observed.fetch_add(1, Ordering::SeqCst); Authorization::Deny } else { Authorization::Allow }
        }))?)).unwrap();
    }
    let report = runtime
        .reindex_note_report_with_plan(&token, &note, &plan)
        .await
        .expect("partial vector failure remains report data");
    if matches!(fault, Fault::Store | Fault::Publication) {
        let writer = runtime.backend().pool().writer().unwrap();
        writer
            .autocommit(|conn| {
                Ok(conn.test_authorizer(None::<fn(AuthContext<'_>) -> Authorization>)?)
            })
            .unwrap();
        assert!(
            sql_attempts.load(Ordering::SeqCst) > 0,
            "real selected SQL fault must execute"
        );
    }
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        2,
        "healthy model after the failing model must execute"
    );
    let current = runtime
        .notes(&token)
        .unwrap()
        .get_note(note.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current, note);
    let text = runtime
        .text_for_notes(&token)
        .unwrap()
        .get_document("local", note.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(text.body, note.content);
    let healthy = runtime
        .vectors_for_model(&token, "healthy")
        .unwrap()
        .get_vectors(&[note.id], "local", "note.content")
        .await
        .unwrap();
    assert_eq!(healthy.get(&note.id), Some(&vec![0.5; 4]));
    assert_eq!(
        report.failures.len(),
        1,
        "one failed model must be retained in the typed report"
    );
    assert_eq!(report.failures[0].model, "broken");
    assert_eq!(report.failures[0].stage, stage);
    assert!(!report.failures[0].error.is_empty());
    assert_eq!(
        report.truncation,
        EmbeddingTruncationReport {
            token_reporting_unavailable: if matches!(fault, Fault::Provider) {
                1
            } else {
                2
            },
            ..Default::default()
        }
    );
}

#[tokio::test]
async fn report_retains_provider_failure_and_healthy_model() {
    assert_report(Fault::Provider, ReindexModelStage::Embedding).await;
}

#[tokio::test]
async fn report_retains_nonfinite_failure_and_healthy_model() {
    assert_report(Fault::NonFinite, ReindexModelStage::VectorValidation).await;
}

#[tokio::test]
async fn report_retains_vector_store_failure_and_healthy_model() {
    assert_report(Fault::Store, ReindexModelStage::VectorStore).await;
}

#[tokio::test]
async fn report_retains_vector_publication_failure_and_healthy_model() {
    assert_report(Fault::Publication, ReindexModelStage::VectorPublication).await;
}

#[tokio::test]
async fn legacy_reindex_keeps_embedding_failure_success() {
    let (runtime, token, note, plan, _) = fixture(Fault::Provider).await;
    runtime
        .reindex_note_with_plan(&token, &note, &plan)
        .await
        .expect("legacy reindex remains best effort for vectors");
}

#[tokio::test]
async fn legacy_post_commit_effects_keep_embedding_failure_success() {
    let (runtime, token, note, _, attempts) = fixture(Fault::Provider).await;
    let plan = crate::atomic_prepare::prepare_update(
        &runtime,
        &token,
        &serde_json::json!({"id": note.id, "content": "legacy committed update", "embed": true}),
        None,
    )
    .await
    .unwrap();
    let outcome = crate::run_atomic_unit(runtime.sql().as_ref(), vec![plan])
        .await
        .unwrap();
    let crate::AtomicRunOutcome::Committed { post_commit } = outcome else {
        panic!("real atomic note update must commit");
    };
    crate::atomic_prepare::apply_post_commit_effects(&runtime, &token, post_commit)
        .await
        .expect("legacy effect consumers retain partial embedding success");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    let current = runtime
        .notes(&token)
        .unwrap()
        .get_note(note.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.content, "legacy committed update");
    assert_eq!(current.version, note.version + 1);
}

#[tokio::test]
async fn report_fts_failure_remains_an_error() {
    let (runtime, token, note, plan, attempts) = fixture(Fault::None).await;
    runtime
        .sql()
        .writer()
        .await
        .unwrap()
        .execute_script("DROP TABLE fts_notes".into())
        .await
        .unwrap();
    runtime
        .reindex_note_report_with_plan(&token, &note, &plan)
        .await
        .expect_err("FTS failure must not become a partial vector report");
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    assert_eq!(
        runtime
            .notes(&token)
            .unwrap()
            .get_note(note.id)
            .await
            .unwrap()
            .unwrap(),
        note
    );
}

async fn tombstone_for_restore(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    note: &Note,
) -> Note {
    runtime
        .text_for_notes(token)
        .unwrap()
        .upsert_document(note_fts_document(note))
        .await
        .unwrap();
    for model in ["broken", "healthy"] {
        runtime
            .vectors_for_model(token, model)
            .unwrap()
            .insert(
                note.id,
                khive_storage::SubstrateKind::Note,
                &note.namespace,
                "note.content",
                vec![vec![0.25; 4]],
            )
            .await
            .unwrap();
    }
    assert!(runtime.delete_note(token, note.id, false).await.unwrap());
    let tombstone = runtime
        .notes(token)
        .unwrap()
        .get_note_including_deleted(note.id)
        .await
        .unwrap()
        .unwrap();
    assert!(tombstone.deleted_at.is_some());
    assert!(runtime
        .text_for_notes(token)
        .unwrap()
        .get_document(&note.namespace, note.id)
        .await
        .unwrap()
        .is_none());
    for model in ["broken", "healthy"] {
        assert!(runtime
            .vectors_for_model(token, model)
            .unwrap()
            .get_vectors(&[note.id], &note.namespace, "note.content")
            .await
            .unwrap()
            .is_empty());
    }
    tombstone
}

async fn assert_restored_indexes(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    tombstone: &Note,
    models: &[&str],
) -> Note {
    let live = runtime
        .notes(token)
        .unwrap()
        .get_note(tombstone.id)
        .await
        .unwrap()
        .unwrap();
    assert!(live.deleted_at.is_none());
    assert_eq!(live.content, tombstone.content);
    assert_eq!(live.version, tombstone.version + 1);
    let text = runtime
        .text_for_notes(token)
        .unwrap()
        .get_document(&live.namespace, live.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(text.body, live.content);
    for model in models {
        let vectors = runtime
            .vectors_for_model(token, model)
            .unwrap()
            .get_vectors(&[live.id], &live.namespace, "note.content")
            .await
            .unwrap();
        assert_eq!(vectors.get(&live.id), Some(&vec![0.5; 4]));
    }
    live
}

#[tokio::test]
async fn restore_note_reports_partial_embedding_failure_after_commit() {
    let embed_calls = Arc::new(AtomicUsize::new(0));
    let (runtime, token, note, _, attempts) =
        fixture_with_embed_calls(Fault::Provider, embed_calls.clone()).await;
    let tombstone = tombstone_for_restore(&runtime, &token, &note).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 0);

    let error = runtime
        .restore_note(&token, note.id)
        .await
        .expect_err("partial model failure must not report unqualified restore success");
    let RuntimeError::Khive(domain) = error.refusal_source() else {
        panic!("expected typed committed degradation: {error:?}");
    };
    let details = domain.details().unwrap();
    assert_eq!(details.get("reason"), Some("post_commit_degraded"));
    assert_eq!(details.get("operation"), Some("restore_note"));
    assert_eq!(details.get("record_id"), Some(note.id.to_string().as_str()));
    assert_eq!(details.get("committed"), Some("true"));
    assert_eq!(details.get("retryable"), Some("false"));
    let failures: serde_json::Value =
        serde_json::from_str(details.get("post_commit_degradations").unwrap()).unwrap();
    assert_eq!(failures.as_array().unwrap().len(), 1);
    assert_eq!(failures[0]["stage"], "embedding");
    let diagnostic = failures[0]["error"].as_str().unwrap();
    assert!(diagnostic.contains("model broken:"));
    assert!(diagnostic.contains("injected provider failure"));
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 1);
    assert_restored_indexes(&runtime, &token, &tombstone, &["healthy"]).await;
    assert!(runtime
        .vectors_for_model(&token, "broken")
        .unwrap()
        .get_vectors(&[note.id], &note.namespace, "note.content")
        .await
        .unwrap()
        .is_empty());
    let projected =
        crate::error_projection::runtime_error_value(error, crate::DomainDisposition::Unknown);
    assert_eq!(projected["domain_disposition"], "committed");
}

#[tokio::test]
async fn healthy_note_restore_indexes_all_models_and_repeat_is_noop() {
    let embed_calls = Arc::new(AtomicUsize::new(0));
    let (runtime, token, note, _, attempts) =
        fixture_with_embed_calls(Fault::None, embed_calls.clone()).await;
    let tombstone = tombstone_for_restore(&runtime, &token, &note).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 0);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 0);

    let (restored, changed) = runtime
        .restore_note(&token, note.id)
        .await
        .unwrap()
        .unwrap();
    assert!(changed);
    let live = assert_restored_indexes(&runtime, &token, &tombstone, &["broken", "healthy"]).await;
    assert_eq!(restored, live);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 2);

    let (repeated, changed) = runtime
        .restore_note(&token, note.id)
        .await
        .unwrap()
        .unwrap();
    assert!(!changed);
    assert_eq!(repeated, live);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        embed_calls.load(Ordering::SeqCst),
        2,
        "the no-op restore must not invoke either cached embedding service"
    );
    assert_eq!(
        assert_restored_indexes(&runtime, &token, &tombstone, &["broken", "healthy"]).await,
        live
    );
}

async fn assert_committed_merge_indexes(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    into: &Note,
    from: &Note,
    summary: &crate::MergeSummary,
    indexed_models: &[&str],
) {
    assert_eq!(summary.kept_id, into.id);
    assert_eq!(summary.removed_id, from.id);
    let notes = runtime.notes(token).unwrap();
    let kept = notes.get_note(into.id).await.unwrap().unwrap();
    assert_eq!(kept.version, into.version + 1);
    assert!(kept.content.contains(&into.content));
    assert!(kept.content.contains(&from.content));
    let removed = notes
        .get_note_including_deleted(from.id)
        .await
        .unwrap()
        .unwrap();
    assert!(removed.deleted_at.is_some());
    assert_eq!(removed.content, from.content);
    let text = runtime
        .text_for_notes(token)
        .unwrap()
        .get_document(&kept.namespace, kept.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(text.body, kept.content);
    for model in indexed_models {
        let vectors = runtime
            .vectors_for_model(token, model)
            .unwrap()
            .get_vectors(&[kept.id], &kept.namespace, "note.content")
            .await
            .unwrap();
        assert_eq!(vectors.get(&kept.id), Some(&vec![0.5; 4]), "{model}");
    }
    let events = runtime
        .events(token)
        .unwrap()
        .query_events(
            khive_storage::EventFilter {
                kinds: vec![khive_types::EventKind::NoteMerged],
                ..Default::default()
            },
            khive_storage::types::PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .unwrap();
    assert_eq!(events.items.len(), 1);
    assert_eq!(events.items[0].payload["into_id"], into.id.to_string());
    assert_eq!(events.items[0].payload["from_id"], from.id.to_string());
}

#[tokio::test]
async fn note_merge_reports_every_model_failure_after_commit() {
    let (runtime, token, note, _, attempts) = fixture(Fault::Provider).await;
    runtime.register_embedder(Provider {
        name: "nonfinite",
        fault: Fault::NonFinite,
        attempts: attempts.clone(),
        embed_calls: Arc::new(AtomicUsize::new(0)),
    });
    let donor = Note::new(
        "local",
        "observation",
        "x".repeat(crate::retrieval::document_embedding_budget("healthy") + 1),
    );
    runtime
        .notes(&token)
        .unwrap()
        .upsert_note(donor.clone())
        .await
        .unwrap();

    let summary = runtime
        .merge_note(
            &token,
            note.id,
            donor.id,
            crate::EntityDedupMergePolicy::PreferInto,
            crate::ContentMergeStrategy::Append,
            false,
        )
        .await
        .expect("partial reindex failure must preserve the committed merge summary");

    let error = summary
        .post_commit_reindex_error
        .as_deref()
        .expect("both model failures must remain visible after the merge commits");
    assert!(error.contains("model broken embedding:"), "{error}");
    assert!(error.contains("injected provider failure"), "{error}");
    assert!(
        error.contains("model nonfinite vector_validation: non-finite output"),
        "{error}"
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert!(summary.embedding_truncation.truncated > 0);
    assert!(summary.embedding_truncation.discarded_bytes > 0);
    assert_committed_merge_indexes(&runtime, &token, &note, &donor, &summary, &["healthy"]).await;
    for model in ["broken", "nonfinite"] {
        assert!(runtime
            .vectors_for_model(&token, model)
            .unwrap()
            .get_vectors(&[note.id], &note.namespace, "note.content")
            .await
            .unwrap()
            .is_empty());
    }
}

#[tokio::test]
async fn healthy_note_merge_keeps_reindex_diagnostics_empty() {
    let (runtime, token, note, _, attempts) = fixture(Fault::None).await;
    let donor = Note::new("local", "observation", "healthy merge donor");
    runtime
        .notes(&token)
        .unwrap()
        .upsert_note(donor.clone())
        .await
        .unwrap();

    let summary = runtime
        .merge_note(
            &token,
            note.id,
            donor.id,
            crate::EntityDedupMergePolicy::PreferInto,
            crate::ContentMergeStrategy::Append,
            false,
        )
        .await
        .unwrap();

    assert_eq!(summary.post_commit_reindex_error, None);
    assert_eq!(
        summary.embedding_truncation,
        EmbeddingTruncationReport {
            token_reporting_unavailable: 2,
            ..Default::default()
        }
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_committed_merge_indexes(
        &runtime,
        &token,
        &note,
        &donor,
        &summary,
        &["broken", "healthy"],
    )
    .await;
}

fn update_notification_counter(runtime: &KhiveRuntime, id: uuid::Uuid) -> Arc<AtomicUsize> {
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    runtime.install_note_mutation_hook(Arc::new(move |kind, notified_id| {
        let observed = observed.clone();
        Box::pin(async move {
            assert_eq!(kind, "observation");
            assert_eq!(notified_id, id);
            observed.fetch_add(1, Ordering::SeqCst);
        })
    }));
    calls
}

pub(crate) fn committed_update_failures(error: &RuntimeError, id: uuid::Uuid) -> serde_json::Value {
    let RuntimeError::Khive(domain) = error.refusal_source() else {
        panic!("expected typed committed degradation: {error:?}");
    };
    let details = domain.details().unwrap();
    assert_eq!(details.get("reason"), Some("post_commit_degraded"));
    assert_eq!(details.get("operation"), Some("update_note"));
    assert_eq!(details.get("record_id"), Some(id.to_string().as_str()));
    assert_eq!(details.get("committed"), Some("true"));
    assert_eq!(details.get("retryable"), Some("false"));
    serde_json::from_str(details.get("post_commit_degradations").unwrap()).unwrap()
}

async fn assert_committed_update(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    before: &Note,
    content: &str,
    models: &[&str],
    updates: usize,
) -> Note {
    let current = runtime
        .notes(token)
        .unwrap()
        .get_note(before.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.content, content);
    assert_eq!(current.version, before.version + 1);
    assert!(current.updated_at > before.updated_at);
    let text = runtime
        .text_for_notes(token)
        .unwrap()
        .get_document(&current.namespace, current.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(text.body, content);
    for model in models {
        let vectors = runtime
            .vectors_for_model(token, model)
            .unwrap()
            .get_vectors(&[current.id], &current.namespace, "note.content")
            .await
            .unwrap();
        assert_eq!(vectors.get(&current.id), Some(&vec![0.5; 4]), "{model}");
    }
    let events = runtime
        .events(token)
        .unwrap()
        .query_events(
            khive_storage::EventFilter {
                kinds: vec![khive_types::EventKind::NoteUpdated],
                ..Default::default()
            },
            khive_storage::PageRequest {
                offset: 0,
                limit: 10,
            },
        )
        .await
        .unwrap();
    assert_eq!(events.items.len(), updates);
    assert!(events
        .items
        .iter()
        .all(|event| event.payload["id"] == current.id.to_string()));
    assert!(events
        .items
        .iter()
        .any(|event| event.payload["version"] == current.version));
    current
}

#[tokio::test]
async fn public_note_update_reports_all_model_failures_after_commit() {
    let embed_calls = Arc::new(AtomicUsize::new(0));
    let (runtime, token, note, _, attempts) =
        fixture_with_embed_calls(Fault::Provider, embed_calls.clone()).await;
    runtime.register_embedder(Provider {
        name: "nonfinite",
        fault: Fault::NonFinite,
        attempts: attempts.clone(),
        embed_calls: embed_calls.clone(),
    });
    let notifications = update_notification_counter(&runtime, note.id);
    let content = "committed canonical update with two model failures";
    let error = runtime
        .update_note_from_snapshot_with_embedding_report(
            &token,
            note.clone(),
            NotePatch {
                content: Some(content.into()),
                write_options: crate::note_write::NoteWriteOptions {
                    embed: Some(true),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
        .expect_err("canonical update must expose every post-commit model failure");
    let failures = committed_update_failures(&error, note.id);
    let failures_array = failures.as_array().unwrap();
    assert_eq!(failures_array.len(), 2);
    assert!(failures_array
        .iter()
        .any(|failure| failure["stage"] == "embedding"
            && failure["error"].as_str().unwrap().contains("model broken:")
            && failure["error"]
                .as_str()
                .unwrap()
                .contains("injected provider failure")));
    assert!(failures_array
        .iter()
        .any(|failure| failure["stage"] == "vector_validation"
            && failure["error"] == "model nonfinite: non-finite output"));
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    assert_eq!(embed_calls.load(Ordering::SeqCst), 2);
    assert_eq!(notifications.load(Ordering::SeqCst), 1);
    assert_committed_update(&runtime, &token, &note, content, &["healthy"], 1).await;
    for model in ["broken", "nonfinite"] {
        assert!(runtime
            .vectors_for_model(&token, model)
            .unwrap()
            .get_vectors(&[note.id], &note.namespace, "note.content")
            .await
            .unwrap()
            .is_empty());
    }
    let projected =
        crate::error_projection::runtime_error_value(error, crate::DomainDisposition::Unknown);
    assert_eq!(projected["domain_disposition"], "committed");
    assert_eq!(projected["details"]["retryable"], "false");
    assert_eq!(
        projected["details"]["post_commit_degradations"],
        failures.to_string()
    );
}

#[tokio::test]
async fn public_note_update_reports_real_vector_publication_refusal_after_commit() {
    let (runtime, token, note, _, attempts) = fixture(Fault::None).await;
    for model in ["broken", "healthy"] {
        runtime.vectors_for_model(&token, model).unwrap();
    }
    let notifications = update_notification_counter(&runtime, note.id);
    let denied = Arc::new(AtomicUsize::new(0));
    {
        let observed = denied.clone();
        let writer = runtime.backend().pool().writer().unwrap();
        writer.autocommit(|conn| Ok(conn.test_authorizer(Some(move |context: AuthContext<'_>| {
            if matches!(context.action, AuthAction::Insert { table_name } if table_name == "vec_broken") {
                observed.fetch_add(1, Ordering::SeqCst);
                Authorization::Deny
            } else {
                Authorization::Allow
            }
        }))?)).unwrap();
    }
    let content = "committed canonical update despite refused vector publication";
    let result = runtime
        .update_note_from_snapshot_with_embedding_report(
            &token,
            note.clone(),
            NotePatch {
                content: Some(content.into()),
                write_options: crate::note_write::NoteWriteOptions {
                    embed: Some(true),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await;
    {
        let writer = runtime.backend().pool().writer().unwrap();
        writer
            .autocommit(|conn| {
                Ok(conn.test_authorizer(None::<fn(AuthContext<'_>) -> Authorization>)?)
            })
            .unwrap();
    }
    assert!(
        denied.load(Ordering::SeqCst) > 0,
        "the real selected INSERT fault must execute"
    );
    let error = result.expect_err("canonical update must expose actual vector publication failure");
    let failures = committed_update_failures(&error, note.id);
    assert_eq!(failures.as_array().unwrap().len(), 1);
    assert_eq!(failures[0]["stage"], "vector_publication");
    assert!(failures[0]["error"]
        .as_str()
        .unwrap()
        .starts_with("model broken: "));
    assert!(failures[0]["error"].as_str().unwrap().len() > "model broken: ".len());
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(notifications.load(Ordering::SeqCst), 1);
    assert_committed_update(&runtime, &token, &note, content, &["healthy"], 1).await;
    assert!(runtime
        .vectors_for_model(&token, "broken")
        .unwrap()
        .get_vectors(&[note.id], &note.namespace, "note.content")
        .await
        .unwrap()
        .is_empty());
}

struct UpdateInputProvider {
    attempts: Arc<AtomicUsize>,
    calls: Arc<AtomicUsize>,
    lengths: Arc<std::sync::Mutex<Vec<usize>>>,
}

struct UpdateInputService {
    inner: Service,
    lengths: Arc<std::sync::Mutex<Vec<usize>>>,
}

#[async_trait::async_trait]
impl EmbedderProvider for UpdateInputProvider {
    fn name(&self) -> &str {
        "healthy"
    }
    fn dimensions(&self) -> usize {
        4
    }
    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(UpdateInputService {
            inner: Service(Fault::None, self.calls.clone()),
            lengths: self.lengths.clone(),
        }))
    }
}

#[async_trait::async_trait]
impl EmbeddingService for UpdateInputService {
    async fn embed(
        &self,
        texts: &[String],
        model: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.lengths
            .lock()
            .unwrap()
            .extend(texts.iter().map(String::len));
        self.inner.embed(texts, model).await
    }
    fn supports_model(&self, model: EmbeddingModel) -> bool {
        self.inner.supports_model(model)
    }
    fn name(&self) -> &'static str {
        "canonical-update-input-probe"
    }
}

#[tokio::test]
async fn public_note_update_keeps_healthy_truncation_success_and_unfenced_noop() {
    let runtime = KhiveRuntime::memory().unwrap();
    let token = NamespaceToken::local();
    let attempts = Arc::new(AtomicUsize::new(0));
    let calls = Arc::new(AtomicUsize::new(0));
    let lengths = Arc::new(std::sync::Mutex::new(Vec::new()));
    runtime.register_embedder(UpdateInputProvider {
        attempts: attempts.clone(),
        calls: calls.clone(),
        lengths: lengths.clone(),
    });
    let note = Note::new("local", "observation", "before healthy update");
    runtime
        .notes(&token)
        .unwrap()
        .upsert_note(note.clone())
        .await
        .unwrap();
    let notifications = update_notification_counter(&runtime, note.id);
    let short = "healthy canonical update";
    let (updated, report) = runtime
        .update_note_from_snapshot_with_embedding_report(
            &token,
            note.clone(),
            NotePatch {
                content: Some(short.into()),
                write_options: crate::note_write::NoteWriteOptions {
                    embed: Some(true),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        report,
        EmbeddingTruncationReport {
            token_reporting_unavailable: 1,
            ..Default::default()
        }
    );
    assert_eq!(
        updated,
        assert_committed_update(&runtime, &token, &note, short, &["healthy"], 1).await
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(notifications.load(Ordering::SeqCst), 1);

    let budget = crate::retrieval::document_embedding_budget("healthy");
    let long = "x".repeat(budget + 5);
    let (truncated, report) = runtime
        .update_note_from_snapshot_with_embedding_report(
            &token,
            updated.clone(),
            NotePatch {
                content: Some(long.clone()),
                write_options: crate::note_write::NoteWriteOptions {
                    embed: Some(true),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
        .expect("healthy truncation remains a successful committed update");
    assert_eq!(report.truncated, 1);
    assert_eq!(report.discarded_bytes, 5);
    assert_eq!(
        truncated,
        assert_committed_update(&runtime, &token, &updated, &long, &["healthy"], 2).await
    );
    assert_eq!(*lengths.lock().unwrap(), vec![short.len(), budget]);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(notifications.load(Ordering::SeqCst), 2);

    let (repeated, report) = runtime
        .update_note_from_snapshot_with_embedding_report(
            &token,
            truncated.clone(),
            NotePatch {
                content: Some(long),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(repeated, truncated);
    assert_eq!(report, EmbeddingTruncationReport::default());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(notifications.load(Ordering::SeqCst), 2);
    let events = runtime
        .events(&token)
        .unwrap()
        .count_events(khive_storage::EventFilter {
            kinds: vec![khive_types::EventKind::NoteUpdated],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(events, 2);
}

#[tokio::test]
async fn an_update_that_keeps_the_text_calls_no_embedder() {
    let embed_calls = Arc::new(AtomicUsize::new(0));
    let (runtime, token, note, _, _) =
        fixture_with_embed_calls(Fault::None, embed_calls.clone()).await;
    // Index the note under both models first; later updates without an
    // explicit `embed` re-embed it only because it already has vectors.
    let (note, _) = runtime
        .update_note_with_embedding_report(
            &token,
            note.id,
            NotePatch {
                content: Some("indexed note report text".into()),
                write_options: crate::note_write::NoteWriteOptions {
                    embed: Some(true),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(embed_calls.load(Ordering::SeqCst), 2);

    // Properties and salience change and the note gets a new version, but the
    // indexed text (name and content) stays the same, so no model is asked.
    let (updated, _) = runtime
        .update_note_with_embedding_report(
            &token,
            note.id,
            NotePatch {
                properties: Some(serde_json::json!({"step": 1})),
                salience: Some(Some(0.3)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(updated.version, note.version + 1);
    assert_eq!(updated.content, note.content);
    assert_eq!(
        embed_calls.load(Ordering::SeqCst),
        2,
        "an update that leaves name and content alone must not re-embed"
    );

    // Control: a content change on the same indexed note, also without an
    // explicit `embed`, embeds once per model.
    runtime
        .update_note_with_embedding_report(
            &token,
            note.id,
            NotePatch {
                content: Some("changed note report text".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(embed_calls.load(Ordering::SeqCst), 4);
}
