//! A resolved, auditable tokenizer and embedding window for derived documents.

use std::slice;
use std::sync::Arc;

use khive_storage::{types::VectorRecord, ContentRef};
use lattice_embed::{EmbedError, EmbeddingModel, EmbeddingRole, EmbeddingService};

use super::document_embedding_budget;
use crate::config::parse_embedding_model_alias;
use crate::embedder_registry::{with_embedding_admission, IdentifiedPassageEngine};
use crate::error::{RuntimeError, RuntimeResult};
use crate::runtime::{KhiveRuntime, NamespaceToken};

/// A stable default passage engine, held across token counting and embedding.
#[doc(hidden)]
pub struct DocumentEmbeddingWindow {
    name: String,
    model: EmbeddingModel,
    embedding_space: String,
    dimensions: usize,
    engine: Arc<IdentifiedPassageEngine>,
    service: Arc<dyn EmbeddingService>,
}

impl DocumentEmbeddingWindow {
    pub fn model_name(&self) -> &str {
        &self.name
    }

    pub fn dimensions(&self) -> usize {
        self.dimensions
    }

    pub fn token_limit(&self) -> usize {
        self.model.max_input_tokens()
    }

    pub fn byte_limit(&self) -> usize {
        document_embedding_budget(&self.name)
    }

    /// Bind the recipe to the loaded artifacts, effective width and input limits.
    pub fn fingerprint(&self, recipe: &str) -> ContentRef {
        let key = serde_json::json!([
            self.name,
            self.embedding_space,
            self.model.document_instruction(),
            self.dimensions(),
            self.token_limit(),
            self.byte_limit(),
            recipe,
        ]);
        VectorRecord::fingerprint_text(&key.to_string())
    }

    /// Counts the complete input. A provider-side cutoff also marks the input as over budget.
    pub async fn count_tokens(&self, text: String) -> RuntimeResult<Option<usize>> {
        if text.len() > self.byte_limit() {
            return Ok(None);
        }
        let counts = with_embedding_admission(async {
            match self
                .service
                .count_tokens(slice::from_ref(&text), self.model, EmbeddingRole::Passage)
                .await
            {
                Ok(counts) => Ok(Some(counts)),
                Err(EmbedError::Unsupported(_)) => Ok(None),
                Err(error) => Err(error),
            }
        })
        .await?;
        let Some(counts) = counts else {
            return Ok(None);
        };
        let [count] = counts.as_slice() else {
            return Err(RuntimeError::Internal(
                "passage tokenizer returned a mismatched count".into(),
            ));
        };
        Ok(Some(if count.truncated() {
            count.before_truncation.max(self.token_limit() + 1)
        } else {
            count.before_truncation
        }))
    }

    /// Return vectors only when every exact input reaches the model in full.
    pub async fn embed_complete(&self, texts: &[String]) -> RuntimeResult<Option<Vec<Vec<f32>>>> {
        if texts.iter().any(|text| text.len() > self.byte_limit()) {
            return Ok(None);
        }
        self.engine
            .embed_complete(
                texts,
                &self.embedding_space,
                self.dimensions,
                self.token_limit(),
            )
            .await
    }
}

impl KhiveRuntime {
    /// Resolve the current default only when its document preparation is attested.
    /// Custom providers without a verified input recipe keep ordinary vectors.
    #[doc(hidden)]
    pub async fn default_document_embedding_window(
        &self,
        token: &NamespaceToken,
    ) -> RuntimeResult<Option<DocumentEmbeddingWindow>> {
        let name = self.default_embedder_name();
        let Some(model) = parse_embedding_model_alias(name).filter(EmbeddingModel::is_local) else {
            return Ok(None);
        };
        let (service, audited) = self
            .embedder_with_input_attestation(name, Some(token))
            .await?;
        if !audited {
            return Ok(None);
        }
        let Some(engine) = self.identified_passage_engine(model)? else {
            return Ok(None);
        };
        let Some((embedding_space, dimensions)) = engine.space().await? else {
            return Ok(None);
        };
        Ok(Some(DocumentEmbeddingWindow {
            name: name.to_owned(),
            model,
            embedding_space,
            dimensions,
            engine,
            service,
        }))
    }
}
