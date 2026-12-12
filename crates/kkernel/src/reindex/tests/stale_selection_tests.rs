//! `--stale-only`: a record keeps its vector only when that vector was written
//! from the text the record holds now; every other case is re-embedded.

mod batching;

use super::*;
use async_trait::async_trait;
use khive_runtime::{EmbedderProvider, NamespaceToken, RuntimeConfig, RuntimeError};
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingService};
use std::sync::{Arc, Mutex};

struct CapturingService(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl EmbeddingService for CapturingService {
    async fn embed(
        &self,
        texts: &[String],
        model: EmbeddingModel,
    ) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.0.lock().unwrap().extend_from_slice(texts);
        Ok(texts
            .iter()
            .map(|_| vec![0.5; model.dimensions()])
            .collect())
    }

    fn supports_model(&self, _model: EmbeddingModel) -> bool {
        true
    }

    fn name(&self) -> &'static str {
        "capturing-stale-selection"
    }
}

struct CapturingProvider(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl EmbedderProvider for CapturingProvider {
    fn name(&self) -> &str {
        "multilingual-e5-small"
    }

    fn dimensions(&self) -> usize {
        EmbeddingModel::MultilingualE5Small.dimensions()
    }

    async fn build(&self) -> Result<Arc<dyn EmbeddingService>, RuntimeError> {
        Ok(Arc::new(CapturingService(Arc::clone(&self.0))))
    }
}

fn audited_runtime() -> (KhiveRuntime, NamespaceToken, Arc<Mutex<Vec<String>>>) {
    let model = EmbeddingModel::MultilingualE5Small;
    let captured = Arc::new(Mutex::new(Vec::new()));
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        embedding_model: Some(model),
        additional_embedding_models: vec![],
        ..RuntimeConfig::default()
    })
    .expect("runtime with built-in model registration");
    runtime.register_test_audited_embedder(model, CapturingProvider(Arc::clone(&captured)));
    let token = runtime
        .authorize(Namespace::parse("local").unwrap())
        .unwrap();
    (runtime, token, captured)
}

async fn stale_pass(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    model_name: &str,
    staged: &[(Uuid, String)],
) -> StaleSelectionReport {
    let mut stale = StaleSelectionReport::default();
    assert_eq!(
        embed_and_store_batch(
            runtime,
            token,
            &[model_name.to_string()],
            "local",
            staged,
            SubstrateKind::Note,
            "note.content",
            VectorSelection::Stale,
            &mut stale,
            &mut BTreeMap::new(),
        )
        .await,
        0,
        "a stale pass over healthy stores fails nothing"
    );
    stale
}

#[tokio::test]
async fn stale_only_reembeds_missing_changed_and_unknown_vectors_and_keeps_current_ones() {
    let (runtime, token, captured) = audited_runtime();
    let model_name = EmbeddingModel::MultilingualE5Small.to_string();
    let mut notes = Vec::new();
    for content in ["kept body", "edited body", "unattributed body"] {
        notes.push(
            runtime
                .create_note(&token, "observation", None, content, None, None, vec![])
                .await
                .expect("create note"),
        );
    }
    let vectors = runtime.vectors_for_model(&token, &model_name).unwrap();

    // Give the first two notes vectors whose input this command attests.
    let attested: Vec<(Uuid, String)> = notes[..2]
        .iter()
        .map(|note| (note.id, note_embedding_text(note)))
        .collect();
    assert_eq!(
        embed_and_store_batch(
            &runtime,
            &token,
            std::slice::from_ref(&model_name),
            "local",
            &attested,
            SubstrateKind::Note,
            "note.content",
            VectorSelection::All,
            &mut StaleSelectionReport::default(),
            &mut BTreeMap::new(),
        )
        .await,
        0
    );
    for note in &notes[..2] {
        let provenance = vectors.provenance(note.id).await.unwrap().unwrap();
        assert!(provenance.text_fingerprint.is_some(), "fixture: attested");
    }
    let unattributed = vectors.provenance(notes[2].id).await.unwrap().unwrap();
    assert_eq!(
        unattributed.text_fingerprint, None,
        "fixture: a vector written by create carries no input fingerprint"
    );
    let absent = Uuid::new_v4();
    assert!(vectors.provenance(absent).await.unwrap().is_none());
    captured.lock().unwrap().clear();

    let edited = "edited body, since changed".to_string();
    let staged = vec![
        (notes[0].id, note_embedding_text(&notes[0])),
        (notes[1].id, edited.clone()),
        (notes[2].id, note_embedding_text(&notes[2])),
        (absent, "a record that has no vector".to_string()),
    ];
    let batched = batching::BatchReader::supported(Arc::clone(&vectors));
    let looping = batching::BatchReader::unsupported(Arc::clone(&vectors));
    let batch_judgments = filter_stale(&runtime, &batched, &model_name, &staged)
        .await
        .unwrap();
    let point_judgments = filter_stale(&runtime, &looping, &model_name, &staged)
        .await
        .unwrap();
    assert_eq!(batch_judgments, point_judgments);
    assert_eq!(
        batch_judgments.0,
        HashSet::from([notes[1].id, notes[2].id, absent])
    );
    assert_eq!(
        batch_judgments.1,
        StaleSelectionReport {
            current: 1,
            missing: 1,
            changed: 1,
            unknown: 1
        }
    );
    assert_eq!(
        batched.calls(),
        (1, Vec::new()),
        "the supported path must never loop through point reads"
    );
    assert_eq!(
        looping.calls(),
        (1, staged.iter().map(|(id, _)| *id).collect()),
        "Unsupported preserves the original per-record fallback"
    );
    let stale = stale_pass(&runtime, &token, &model_name, &staged).await;
    assert_eq!(
        stale,
        StaleSelectionReport {
            current: 1,
            missing: 1,
            changed: 1,
            unknown: 1,
        }
    );
    let embedded = captured.lock().unwrap().clone();
    assert_eq!(embedded.len(), 3, "{embedded:?}");
    assert!(
        !embedded.iter().any(|text| text.contains("kept body")),
        "a current vector is not re-embedded: {embedded:?}"
    );
    assert!(
        embedded.iter().any(|text| text.contains(&edited)),
        "the changed text is what gets embedded: {embedded:?}"
    );
    for (id, _) in &staged {
        let provenance = vectors.provenance(*id).await.unwrap().unwrap();
        assert!(provenance.text_fingerprint.is_some(), "{id} attested now");
    }

    // Nothing changed since: a second pass keeps every vector and embeds nothing.
    captured.lock().unwrap().clear();
    let again = stale_pass(&runtime, &token, &model_name, &staged).await;
    assert_eq!(
        again,
        StaleSelectionReport {
            current: 4,
            ..StaleSelectionReport::default()
        }
    );
    assert!(captured.lock().unwrap().is_empty());
}

#[test]
fn stale_only_parses_and_refuses_keep_existing_fts_only_and_a_record_id() {
    let parsed = ReindexArgs::try_parse_from(["reindex", "--stale-only"]).unwrap();
    assert!(parsed.stale_only);
    assert!(!parsed.keep_existing);
    let id = Uuid::new_v4().to_string();
    for other in [
        vec!["--keep-existing"],
        vec!["--fts-only"],
        vec!["--id", id.as_str()],
    ] {
        let mut argv = vec!["reindex", "--stale-only"];
        argv.extend(other.iter().copied());
        assert!(
            ReindexArgs::try_parse_from(&argv).is_err(),
            "{argv:?} must be refused"
        );
    }
}

#[test]
fn stale_selection_is_reported_only_for_a_stale_only_run() {
    let mut report = report_with(0, 0, false);
    let json = serde_json::to_value(&report).unwrap();
    assert!(json.get("stale_selection").is_none(), "{json}");
    report.stale_selection = Some(StaleSelectionReport {
        current: 3,
        missing: 2,
        changed: 1,
        unknown: 0,
    });
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(
        json["stale_selection"],
        serde_json::json!({"current": 3, "missing": 2, "changed": 1, "unknown": 0})
    );
    assert!(render_human_report(&report).contains(
        "Stale selection: 3 current (kept), 2 missing, 1 changed, 0 unknown (re-embedded)"
    ));
}
