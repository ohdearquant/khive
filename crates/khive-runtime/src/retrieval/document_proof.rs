use super::{bounded_embedding_input, document_embedding_budget, prepared_document_fingerprint};
use crate::config::sanitize_key;
use crate::RuntimeResult;
use khive_storage::ContentRef;
use lattice_embed::EmbeddingModel;

#[doc(hidden)]
pub use khive_db::stores::vectors::EntityVectorSnapshot;

/// Proof that the registered provider uses the runtime-audited document preparation.
pub struct AuditedDocumentModel {
    pub(crate) model: EmbeddingModel,
}

impl AuditedDocumentModel {
    pub fn model_key(&self) -> String {
        sanitize_key(&self.model.to_string())
    }

    pub fn dimensions(&self) -> usize {
        self.model.dimensions()
    }

    pub fn fingerprint(&self, text: &str) -> ContentRef {
        let (input, _) =
            bounded_embedding_input(text, document_embedding_budget(&self.model.to_string()));
        prepared_document_fingerprint(input, self.model)
    }

    pub fn is_active_in(&self, snapshot: &EntityVectorSnapshot) -> RuntimeResult<bool> {
        Ok(snapshot.has_model(
            &self.model_key(),
            &self.model.to_string(),
            self.model.model_id(),
            self.model.key_version(),
            self.model.dimensions(),
        )?)
    }
}
