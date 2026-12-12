//! Share model instances during fresh assembly without sharing vector storage.

use super::*;

impl KhiveRuntime {
    /// Assemble a separate backend using an existing runtime's model instances.
    ///
    /// This fresh-construction seam performs the same configuration, persisted
    /// index and model-registration checks as [`Self::try_from_backend`]. Its
    /// prepared embedding configuration must exactly match `source`; other
    /// runtime configuration and storage remain independent. It shares the
    /// provider registry and lazy service cells, including already loaded models,
    /// without building another registry or loading any weights here.
    ///
    /// The backend, vector stores, named-vector caches and core routing are not
    /// inherited. A project host may subsequently point `core()` at the project's
    /// own backend. Use the ordinary constructor for an embedding-disabled store.
    pub fn try_from_backend_with_shared_embedders(
        backend: Arc<StorageBackend>,
        config: RuntimeConfig,
        source: &Self,
    ) -> RuntimeResult<Self> {
        Self::try_from_backend_with_background(backend, config, None, Some(source))
    }

    pub(super) fn check_shared_embedding_config(
        config: &RuntimeConfig,
        source: &Self,
    ) -> RuntimeResult<()> {
        if config.engines != source.config.engines
            || config.embedding_model != source.config.embedding_model
            || config.additional_embedding_models != source.config.additional_embedding_models
        {
            return Err(RuntimeError::InvalidInput(
                "shared embedders require the same prepared embedding configuration".into(),
            ));
        }
        Ok(())
    }
}
