//! Full-text search capability.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

use crate::capability::StorageCapability;
use crate::error::StorageError;
use crate::types::{
    BatchWriteSummary, IndexRebuildScope, StorageResult, TextDocument, TextFilter, TextIndexStats,
    TextSearchHit, TextSearchOptions, TextSearchReport, TextSearchRequest, TextTermStats,
    TextTermStatsRequest,
};

/// Opens a full-text store for one table and tokenizer binding.
pub trait TextSearchFactory: Send + Sync + 'static {
    fn open(&self, table_key: &str, tokenizer: &str) -> StorageResult<Arc<dyn TextSearch>>;
}

/// Full-text search capability over indexed documents.
#[async_trait]
pub trait TextSearch: Send + Sync + 'static {
    /// Index or update a single text document.
    async fn upsert_document(&self, document: TextDocument) -> StorageResult<()>;
    /// Index or update a batch of text documents.
    async fn upsert_documents(
        &self,
        documents: Vec<TextDocument>,
    ) -> StorageResult<BatchWriteSummary>;
    /// Remove a document from the text index.
    async fn delete_document(&self, namespace: &str, subject_id: Uuid) -> StorageResult<bool>;
    /// Fetch an indexed document by namespace and subject ID.
    async fn get_document(
        &self,
        namespace: &str,
        subject_id: Uuid,
    ) -> StorageResult<Option<TextDocument>>;
    /// Run a full-text search query and return ranked hits.
    async fn search(&self, request: TextSearchRequest) -> StorageResult<Vec<TextSearchHit>>;
    /// Count documents matching a filter.
    async fn count(&self, filter: TextFilter) -> StorageResult<u64>;
    /// Return index metadata and health statistics.
    async fn stats(&self) -> StorageResult<TextIndexStats>;
    /// Rebuild the text index, optionally scoped to a subset of entries.
    async fn rebuild(&self, scope: IndexRebuildScope) -> StorageResult<TextIndexStats>;

    /// Search with explicit gather options (candidate-gather optimization).
    ///
    /// Default delegates to `search` when options are default (Ranked mode).
    /// Backends that do not implement this return `StorageError::Unsupported`
    /// for non-default options, which the caller must handle by falling back
    /// or propagating.
    async fn search_with_options(
        &self,
        request: TextSearchRequest,
        options: TextSearchOptions,
    ) -> StorageResult<Vec<TextSearchHit>> {
        if options == TextSearchOptions::default() {
            self.search(request).await
        } else {
            Err(StorageError::Unsupported {
                capability: StorageCapability::Text,
                operation: "search_with_options".into(),
                message: "this backend does not implement non-default gather options".into(),
            })
        }
    }

    /// Search with explicit gather options and report how the hits were gathered.
    ///
    /// `short_term_scan_rows` bounds the rows a backend may read for a query
    /// whose every term is too short for its index; 0 turns that scan off. The
    /// default returns [`Self::search_with_options`]'s hits and reports no scan.
    async fn search_report(
        &self,
        request: TextSearchRequest,
        options: TextSearchOptions,
        short_term_scan_rows: u32,
    ) -> StorageResult<TextSearchReport> {
        let _ = short_term_scan_rows;
        Ok(TextSearchReport {
            hits: self.search_with_options(request, options).await?,
            short_term_scan: None,
        })
    }

    /// Return per-term document frequency and IDF for a set of query terms.
    ///
    /// Default returns `StorageError::Unsupported`. Only FTS5-backed stores
    /// provide a concrete implementation.
    async fn term_stats(
        &self,
        _request: TextTermStatsRequest,
    ) -> StorageResult<Vec<TextTermStats>> {
        Err(StorageError::Unsupported {
            capability: StorageCapability::Text,
            operation: "term_stats".into(),
            message: "this backend does not implement term_stats".into(),
        })
    }
}
