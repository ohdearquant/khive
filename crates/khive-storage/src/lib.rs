//! Storage capability traits: `SqlAccess`, `VectorStore`, `TextSearch`,
//! `GraphStore`, `NoteStore`, `EntityStore`, `EventStore`, `SparseStore`,
//! `BlobStore`, and `AttachmentStore`.

pub mod agent;
pub mod attachment;
pub mod blob;
pub mod capability;
pub mod embedding_space;
pub mod entity;
mod env;
pub mod error;
pub mod event;
pub mod graph;
pub mod note;
pub mod operation_context;
pub mod postgres_url;
pub mod request_context;
pub mod secret_scan;
pub mod sparse;
pub mod sql;
pub mod sql_render;
pub mod telemetry;
#[cfg(feature = "test-support")]
pub mod test_support;
pub mod text;
pub mod transfer;
pub mod tx_registry;
pub mod types;
pub mod usage;
pub mod vectors;

pub use agent::AgentStore;
pub use attachment::{
    Attachment, AttachmentReadReport, AttachmentStore, AttachmentSubstrate, NewAttachment,
};
pub use blob::{
    BlobOrphanSweepConfig, BlobOrphanSweepResult, BlobStore, ContentRef, UploadId,
    MAX_BLOB_WHOLE_BYTES,
};
pub use capability::StorageCapability;
pub use embedding_space::{EmbeddingSpaceIdentity, EmbeddingSpaceIdentityError, EmbeddingSpaceKey};
pub use entity::{
    Entity, EntityAlias, EntityAliasOrigin, EntityFilter, EntityKeyHolder, EntityStore,
};
pub use env::read_env_number;
pub use error::{CapacityUnavailablePhase, StorageError, WriterTaskRequestState};

pub use event::{
    Event, EventFilter, EventObservation, EventStore, EventView, ObservationRole, ReferentKind,
};
pub use graph::{
    EdgeInsertIfAbsentOutcome, GraphGuardValueKind, GraphStatementGuard,
    GraphStatementGuardFailure, GraphStatementGuardFailureReason, GraphStore,
};
pub use khive_types::vector::{
    decode_f32_le, decode_f32_native, encode_f32_le, encode_f32_native, VectorCodecError,
};
pub use note::{FilterOp, Note, NoteFilter, NoteStore, NoteVisibility, SortDir};
pub use postgres_url::{
    validate_postgres_schema_name, PostgresSchemaNameError, PostgresUrl, PostgresUrlError,
    DEFAULT_POSTGRES_PORT, MAX_POSTGRES_IDENTIFIER_BYTES,
};
pub use request_context::{
    await_request_read_phase, capture_request_read_context, current_request_client_cwd,
    current_request_id, effective_request_read_deadline, ensure_request_read_active,
    inherit_request_read_cancellation, inherit_request_read_context, request_read_ceiling_passed,
    request_read_is_cancelled, request_read_timeout_from_env, scope_request_client_cwd,
    scope_request_id, scope_request_read_cancellation, scope_request_read_ceiling,
    scope_request_read_deadline, scope_request_read_deadline_at,
    wait_for_request_read_cancellation, PassedReadCeiling, RequestReadContext, RequestReadDeadline,
    RequestReadStopReason, DEFAULT_REQUEST_READ_TIMEOUT_SECS,
};
pub use sparse::{SparseStore, SparseStoreFactory};
pub use sql::{
    same_store, validate_pack_postgres_migrations, AtomicUnitOp, BoxFuture, DatabaseCopy,
    PackPostgresMigration, PackPostgresMigrationError, SqlAccess, SqlDialect, SqlReader,
    SqlRowConsumer, SqlWriter, TopLevelMaintenance,
};
pub use sql_render::{quote_postgres_ident, render_sql, SqlRenderError};
pub use telemetry::{
    ChannelBackoffArmedPayload, ChannelBackoffResetPayload, ChannelHeartbeatPersistFailedPayload,
    ChannelPollFailedPayload, ChannelPollStartedPayload, ChannelPollSucceededPayload,
    CheckpointOutcomeRecordedPayload, ConfigLockedPayload, LifecycleEvent, PhaseCancelledPayload,
    PhaseCompletedPayload, PhaseStartedPayload,
};
pub use text::{TextSearch, TextSearchFactory};
pub use transfer::{
    parity_report, parity_report_from_ndjson, parity_report_from_parsed, ParityReport, TableParity,
    TransferStore, TransferSummary, TransferTable,
};
pub use types::StorageResult;
pub use vectors::{VectorStore, VectorStoreFactory};

pub use types::{
    BatchWriteError, BatchWriteErrorClass, BatchWriteErrorCount, BatchWriteRetryability,
    BatchWriteSummary, BoundedCount, DeleteMode, DirectedNeighborHit, Direction, Edge, EdgeFilter,
    EdgeSeekPage, EdgeSortField, EdgeUpsertDisposition, EdgeUpsertRefusal, EdgeUpsertRequest,
    EdgeUpsertResult, GraphPath, GuardedBatchOutcome, GuardedBatchRefusal, GuardedEdgeBatchRefusal,
    GuardedEdgeBatchUpsertOutcome, GuardedEdgeUpsertOutcome, GuardedWriteOutcome,
    IndexRebuildScope, LimitReport, LinkId, MissingEndpoints, NeighborCursor, NeighborHit,
    NeighborQuery, OrphanSweepConfig, OrphanSweepResult, Page, PageRequest, PathNode,
    PropertyFilter, PropertyOp, SeekCursor, SeekPage, ShortTermScan, SortDirection, SortOrder,
    SparseRecord, SparseSearchHit, SparseSearchRequest, SparseVector, SqlRow, SqlStatement,
    SqlValue, TextDocument, TextFilter, TextGatherMode, TextIndexStats, TextQueryMode,
    TextSearchHit, TextSearchOptions, TextSearchReport, TextSearchRequest, TextTermStats,
    TextTermStatsRequest, TimeRange, TraversalExecutionBudget, TraversalOptions, TraversalRequest,
    VectorIndexKind, VectorMetadataFilter, VectorRecord, VectorScanEntry, VectorScanPage,
    VectorScanRequest, VectorSearchHit, VectorSearchRequest, VectorStoreCapabilities,
    VectorStoreInfo, DEFAULT_TRAVERSAL_LIMIT, MAX_BATCH_WRITE_ERROR_DETAILS,
    MAX_BATCH_WRITE_ERROR_MESSAGE_CHARS, MAX_SPARSE_SEARCH_TOP_K, MAX_TRAVERSAL_DEPTH,
    MAX_TRAVERSAL_LIMIT, MAX_TRAVERSAL_MILLIS, MAX_TRAVERSAL_ROOTS, MAX_TRAVERSAL_WORK,
};

pub use khive_types::{
    AgentRecord, AgentState, EdgeCategory, EdgeRelation, EventOutcome, SubstrateKind,
    TerminalReason,
};

/// The current time as microseconds since the Unix epoch, the unit stored
/// rows use for their timestamps.
pub fn now_micros() -> i64 {
    chrono::Utc::now().timestamp_micros()
}
