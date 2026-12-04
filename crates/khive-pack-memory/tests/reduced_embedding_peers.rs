#[path = "../../khive-runtime/tests/support/receipt_credentials.rs"]
mod receipt_credentials;

use std::sync::Arc;

use async_trait::async_trait;
use khive_pack_kg::KgPack;
use khive_pack_memory::MemoryPack;
use khive_runtime::{
    EmbedderProvider, EngineConfig, KhiveRuntime, RuntimeConfig, RuntimeResult, VerbRegistryBuilder,
};
use lattice_embed::{EmbeddingModel, EmbeddingService};
use serde_json::json;

const NATIVE: &str = "embeddinggemma-2";
const REDUCED: &str = "embeddinggemma-2@256";

#[derive(Clone)]
struct FixtureProvider {
    name: &'static str,
    width: usize,
}

#[async_trait]
impl EmbedderProvider for FixtureProvider {
    fn name(&self) -> &str {
        self.name
    }

    fn dimensions(&self) -> usize {
        self.width
    }

    async fn build(&self) -> RuntimeResult<Arc<dyn EmbeddingService>> {
        Ok(Arc::new(self.clone()))
    }
}

#[async_trait]
impl EmbeddingService for FixtureProvider {
    async fn embed(
        &self,
        texts: &[String],
        model: EmbeddingModel,
    ) -> lattice_embed::Result<Vec<Vec<f32>>> {
        assert_eq!(model, EmbeddingModel::EmbeddingGemma2);
        let mut vector = vec![0.0; self.width];
        vector[0] = 1.0;
        Ok(vec![vector; texts.len()])
    }

    fn supports_model(&self, model: EmbeddingModel) -> bool {
        model == EmbeddingModel::EmbeddingGemma2
    }

    fn name(&self) -> &'static str {
        "configured-width-test"
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn recall_candidates_and_fusion_keep_configured_widths_independent() {
    let runtime = receipt_credentials::with_receipt_credentials(
        KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            actor_id: None,
            brain_profile: None,
            engines: Some(vec![
                EngineConfig {
                    name: NATIVE.into(),
                    weight: 1.0,
                    dims: Some(256),
                },
                EngineConfig {
                    name: NATIVE.into(),
                    weight: 1.0,
                    dims: None,
                },
            ]),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap(),
    );
    assert!(runtime.backend().pool().canonical_path().is_none());
    runtime.finalize_embedding_engines().unwrap();
    for (name, width) in [(REDUCED, 256), (NATIVE, 768)] {
        runtime
            .replace_bound_embedder_for_test(FixtureProvider { name, width })
            .unwrap();
    }
    let mut builder = VerbRegistryBuilder::new();
    builder.with_actor_id(Some("configured-width-test".into()));
    builder.with_default_namespace("local");
    builder.register(KgPack::new(runtime.clone()));
    builder.register(MemoryPack::new_with_index_role(runtime, false));
    let registry = builder.build().unwrap();
    let mut expected = Vec::new();
    for (engine, content) in [(REDUCED, "copper gears"), (NATIVE, "brass bearings")] {
        let memory = registry
            .dispatch(
                "memory.remember",
                json!({
                    "content": content,
                    "memory_type": "semantic",
                    "namespace": "local",
                    "embedding_model": engine,
                }),
            )
            .await
            .unwrap();
        expected.push((engine, memory["id"].clone()));
    }

    let recall = registry
        .dispatch(
            "memory.recall_candidates",
            json!({"query": "orchard landscape", "namespace": "local", "limit": 5}),
        )
        .await
        .unwrap();
    let arms = recall["vector_candidates_per_model"].as_object().unwrap();
    assert_eq!(arms.len(), 2, "{recall}");
    for (engine, id) in &expected {
        let arm = arms[*engine].as_array().unwrap();
        assert_eq!(arm.len(), 1, "{engine}: {arm:?}");
        assert_eq!(&arm[0]["id"], id);
        assert_eq!(arm[0]["rank"], 1);
    }

    let fused = registry
        .dispatch(
            "memory.recall_fuse",
            json!({"query": "orchard landscape", "namespace": "local", "limit": 5}),
        )
        .await
        .unwrap();
    let hits = fused["fused_candidates"].as_array().unwrap();
    assert_eq!(hits.len(), 2, "{fused}");
    for (_, id) in &expected {
        assert!(
            hits.iter()
                .any(|hit| &hit["id"] == id && hit["source"] == "vector"),
            "{fused}"
        );
    }
}
