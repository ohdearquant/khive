//! khive-runtime: composable Service API used by daemon, MCP server, and CLI.
//!
//! Wraps `StorageBackend` and query compilation into a single Rust API surface.

mod canonical_apply;
pub use canonical_apply::{
    canonical_edge_record, canonical_entity_record, canonical_note_record,
    prepare_canonical_changeset, prepare_canonical_changeset_within,
};

#[cfg(test)]
mod test_process;

pub mod actor_identity;
pub mod agent_lifecycle;
#[doc(hidden)]
pub use khive_retrieval::ann::registry as ann_registry;
pub mod atomic_message;
pub mod atomic_plan;
pub mod atomic_prepare;
pub mod atomic_runner;
pub mod attachment_cutover;
pub use attachment_cutover::{
    coordinate_attachment_cutover, coordinate_empty_secondary_attachment_cutover,
    legacy_preference_model_count, require_secondary_attachment_empty,
};
pub mod audit_batch;
pub mod audit_error;
pub mod backend_handle;
pub mod blob;
pub mod blob_tree;
pub mod bounded_read;
pub mod build_info;
mod code_map_runtime;
pub mod core_stores;
pub use code_map_runtime::{
    CodeMapRegistry, FileIdentity, RegisteredCodeMap, RegistrationGeneration,
};
pub mod comm_recipient;
pub mod comm_transport;
mod project_registry;
pub use project_registry::{
    ProjectConfig, ProjectRegistry, ProjectVisibility, RegisteredProject, TextExport,
};
mod project_serving;
pub use project_serving::{ProjectInstall, ProjectServing};
pub mod config;
pub mod config_ledger;
pub mod context;
pub mod cost_unit;
pub mod credentials;
pub mod node_pins;
mod visibility_receipts;
pub use visibility_receipts::AuthenticatedVisibilityReceipt;
pub mod curation;
pub mod daemon;
pub mod email_message_id;
pub mod embedder_registry;
pub mod embedding;
pub mod embedding_reranker;
pub mod embedding_warning;
pub mod engine_config;
pub mod entity_write;
pub mod error;
mod error_projection;
mod event_actor_scope;
mod event_cursor_walk;
mod event_page;
mod event_plane_read;
mod event_store_guard;
pub mod events_split;
mod fence_identity;
pub mod file_policy;
pub mod fusion;
pub mod graph_traversal;
pub mod hooks;
mod index_repair;
#[cfg(feature = "native-rerank")]
pub mod native_reranker;
mod query_expansion;
mod query_expansion_config;
pub use query_expansion::{
    ExpansionBudget, ExpansionCharge, ExpansionParentStop, ExpansionScope, ExpansionSeedPolicy,
    QueryExpander, QueryExpansionRequest,
};
pub use query_expansion_config::{ExpansionLimits, QueryExpanderIdentity, QueryExpansionPolicy};
mod query_tuple_limit;
pub use index_repair::IndexRepairReport;
pub mod channel_section;
#[cfg(test)]
mod channel_section_tests;
pub mod channel_send;
pub mod graph_lint;
#[doc(hidden)]
pub mod gtd_audit;
pub mod input_schema;
pub mod keyed_memory;
#[cfg(test)]
mod keyed_memory_tests;
pub mod keyed_message;
mod kg_read;
mod live_until;
mod mailbox_view;
mod note_create;
mod note_index;
mod note_patch;
mod note_read;
pub mod note_search_ann;
mod note_store_guard;
mod note_validation;
pub mod note_write;
#[cfg(test)]
mod note_write_tests;
pub mod objectives;
pub mod op_receipt;
pub mod operations;
mod outbound_email_policy;
pub use outbound_email_policy::OutboundEmailPolicy;
pub use outbound_email_policy::{
    inbound_email_is_suppressed, outbound_email_is_suppressed, EmailSuppression,
    EmailSuppressionKind, EmailSuppressionScope, SuppressionMirror,
};
pub mod pack;
pub mod pack_metadata;
#[cfg(feature = "postgres")]
mod postgres_project;
#[cfg(feature = "postgres")]
pub use khive_db_postgres::OpenMode as PostgresOpenMode;
#[cfg(feature = "postgres")]
pub use postgres_project::PostgresProject;
mod params;
pub mod phase_events;
pub mod portability;
pub mod preference_verification;
pub mod presentation;
pub mod process_group;
pub mod process_retry;
#[doc(hidden)]
pub mod recall_hook;
pub mod reference_resolution;
pub mod reference_ring;
pub mod registry;
pub mod resource;
pub mod resource_admission;
pub mod retrieval;
pub mod runtime;
pub mod search_audit;
pub mod secret_gate;
pub(crate) mod secret_gate_finalizer;
mod sql_include;
#[cfg(test)]
mod stage_overlap_tests;
mod stage_seam;
mod streams;
pub mod telemetry_config;
pub use streams::{
    refusal_value, StreamAppendDisposition, StreamAppendFailure, StreamAppendSpec,
    StreamBatchMember, StreamBatchRefusal, StreamObservation, StreamWriteSpec,
};
pub mod time_anchor;
pub use khive_storage::usage;
pub mod validation;

pub use context::{ContextContributor, ContextRequest, ContextSlice, ScoreSemantics};

pub use actor_identity::{actor_is_unattributed, resolve_actor, should_warn_unattributed_actor};
pub use agent_lifecycle::{
    apply_transition, spawn_fingerprint, AgentRecord, AgentState, IllegalTransition,
    TerminalReason, Transition, Trigger,
};
pub use atomic_message::{create_notes_atomic_with_report, AtomicNoteSpec};
pub use atomic_plan::{
    AddEntityPlan, AddNotePlan, AffectedRowGuard, DeletePlan, GovernanceOp, GovernancePlan,
    GtdCompletePlan, GtdTransitionPlan, LinkPlan, MergePlan, PlanPredicate, PlanStatement,
    PostCommitEffect, UpdatePlan,
};
pub use atomic_runner::{
    run_atomic_unit, AtomicOpFailure, AtomicOpPlan, AtomicRunOutcome, AtomicRunnerError,
    CommittedPostCommitEffects,
};
pub use backend_handle::{BackendHandle, BackendHandleError, RetrievalTier};
pub use blob::{
    resolve_blob_store, resolve_blob_store_for_mode, BlobHydrator, GovernedBlobError, VerifiedBlob,
    DEFAULT_BLOB_HYDRATION_BYTES,
};
pub use build_info::{BuildInfo, BUILD_INFO, BUILD_VERSION};
pub use config::{
    ann_fresh_tail_enabled_from_env, client_cwd_from_process, process_ref_from_env,
    WalCeilingSource,
};
pub use core_stores::{CoreStoreBinding, CoreStores, RecordRow};
pub use cost_unit::{base_resource_payload, cost_unit_for_dispatch, resource_payload};
pub use curation::{
    entity_embedding_text, entity_fts_document, entity_merge_guard_compared_values,
    entity_merge_guard_error, entity_merge_guard_refusal_message, note_embedding_text,
    note_fts_document, validate_entity_merge_floor, ContentMergeStrategy, EdgeListFilter,
    EdgePatch, EntityDedupMergePolicy, EntityMergeGuard, EntityPatch, GuardedNoteMerge,
    MergeAssertion, MergeEdgeConflictPreimage, MergeEdgePreimage, MergeKey, MergeKeyConflict,
    MergeKeyMove, MergeSummary, MergeTxBudgetReport, MergeTxLimits, NoteMergeGuard, NotePatch,
    NoteUpdatePolicy, UnitCheck, UnitCheckDecision,
};
#[cfg(unix)]
pub use daemon::{acquire_recovery_lock, pid_path, run_daemon, socket_path, DaemonDispatch};
pub use daemon::{
    active_phase_names, background_task_count, background_task_names, daemon_shutdown_token,
    recall_ledger_snapshot, register_active_phase, spawn_named_tracked_task, track_background_task,
    track_named_background_task, track_recall_ledger_task, DaemonRequestFrame, DaemonResponseFrame,
    PhaseGuard, PROTOCOL_VERSION, UNNAMED_BACKGROUND_TASK,
};
pub use email_message_id::{EmailMessageIdDomains, HISTORICAL_DOMAINS_ENV};
pub use embedder_registry::{EmbedderProvider, EmbedderRegistry, LatticeEmbedderProvider};
pub use embedding::{EmbeddingModelRecord, EmbeddingModelStatus};
pub use embedding_reranker::{EmbeddingCosineReranker, EmbeddingRerankHit};
pub use engine_config::{
    config_from_env, read_computer_key, resolve_wal_ceiling, BackendConfig, BackendKind,
    BlobConfig, BrainSectionConfig, CodeIngestSectionConfig, CodeMapConfig, ComputerEndpoint,
    ComputerKey, ComputerKeyError, ComputerKeyRefusal, ComputerSectionConfig, ConfigError,
    EngineConfig, GateSectionConfig, GitDigestSectionConfig, GitRepoAccess, GitWriteEntryConfig,
    GitWriteSectionConfig, KhiveConfig, KnowledgeSectionConfig, MemorySectionConfig,
    NamespaceBindingRow, PackConfig, PostgresBackendSettings, ResolvedWalCeiling,
    ShareSectionConfig, ShareTargetConfig, StorageSectionConfig, COMMAND_RUNNING_PACKS,
    COMPUTER_ROUTABLE_PACKS, DEFAULT_COMPUTER_CALL_TIMEOUT_S, DEFAULT_SHARE_FILES,
    DEFAULT_SHARE_TOTAL_BYTES, MAX_COMPUTER_CALL_TIMEOUT_S, MAX_COMPUTER_KEY_BYTES,
    MAX_SHARE_FILES, MAX_SHARE_FILE_BYTES, MAX_SHARE_TOTAL_BYTES,
};
pub use error::{
    fts_text_leg_or_err, AdmissionFailureContext, AuditObligationFailure, AuditObligationReason,
    ChannelIngestFailureClass, DenialAuditOutcome, DenialReceipt, DispatchError, DomainDisposition,
    GuardedWriteFailure, ReceiptRefusal, RefusalEventContext, RefusalEventRecording,
    RefusalRecordingErrorClass, RuntimeError, RuntimeResult, WriterPoolCheckoutTimeoutContext,
    WriterTaskFailureContext, SQLITE_WAL_CAPACITY_REFUSED_STAGE,
    SQLITE_WAL_CAPACITY_UNAVAILABLE_STAGE, WRITER_ADMISSION_SCOPE,
    WRITER_POOL_CHECKOUT_TIMEOUT_STAGE, WRITER_QUEUE_SATURATED_STAGE,
    WRITER_TASK_REQUEST_FAILED_STAGE, WRITER_TASK_TERMINATED_STAGE,
};
pub use error_projection::{
    failure_entry_parts, failure_error_disposition, runtime_error_value, FailureEntryParts,
    FailureEntrySource,
};
pub use event_actor_scope::{resolve_event_actor_read_scope, EventActorReadScope};
pub use event_cursor_walk::{visit_events_cursor_walk, EventCursorWalkError};
pub use event_page::{
    page_budget_exceeded_error, row_exceeds_budget_error, EventReadPageRequest, EventReadPageResult,
};
#[cfg(any(test, feature = "test-internals"))]
#[doc(hidden)]
pub use event_plane_read::test_support_exports as event_plane_read_test_support;
pub use event_store_guard::EventAttribution;
pub use fusion::FusionStrategy;
pub use graph_traversal::PathNode;
pub use kg_read::{KgNeighborRead, KgNeighborWindow};
mod memory_census;
mod neighbor_cursor;
mod opaque_cursor;
mod supersede_reference;
pub use khive_db::env::{env_flag, env_parse_or};
pub use khive_db::{
    checkpoint_once, run_checkpoint_task, run_migrations, stores::event::event_insert_statements,
    CheckpointConfig, CheckpointLifecycleOwner, CheckpointTick, ConnectionPool, StorageBackend,
};
pub use khive_gate::{
    classify_operation, is_valid_mailbox_actor_label, split_stamped_label, ActorRef, AllowAllGate,
    AuditDecision, AuditEvent, CallerEnrollmentGate, Gate, GateContext, GateDecision, GateError,
    GateRef, GateRequest, MailboxPolicyError, MailboxReadGate, NamespaceBinding,
    NamespaceBindingMode, NamespaceBindings, Obligation, OperationAccess, WouldRefuse,
    WouldRefuseById, CLASSIFIED_OPERATIONS, OPERATION_CLASSIFIER_VERSION,
    RUNTIME_STAMPED_ACTOR_KINDS,
};
pub use khive_storage::types::TraversalOptions;
pub use khive_storage::{EventObservation, EventView, ObservationRole, ReferentKind};
pub use khive_types::namespace::Namespace;
pub use mailbox_view::MailboxView;
pub use memory_census::{
    CensusNamespace, MemoryCensusError, MemoryCensusFinding, MemoryCensusPage, MemoryCensusScope,
};
#[cfg(feature = "native-rerank")]
pub use native_reranker::RuntimeRerankDocumentResolver;
pub use neighbor_cursor::{
    KgNeighborScan, NeighborContinuation, NeighborCursorQuery, NeighborCursorScope,
};
pub use note_create::{effective_create_tags, EffectiveCreateTags};
pub use note_patch::NotePatchOutcome;
pub use objectives::{
    AmplifiedDecayAwareSalienceObjective, DecayAwareSalienceObjective, GraphProximityObjective,
    MemoryRecallPipeline, NoteCandidate, RerankerObjective, RetrievalCandidate, RrfFusionObjective,
    TemporalRecencyObjective, TextRelevanceObjective, VectorSimilarityObjective,
};
#[cfg(any(test, feature = "fault-injection"))]
pub use operations::{
    arm_entity_compensation_fail_scoped, arm_fts_fail_many_partial_scoped,
    arm_fts_fail_many_scoped, arm_fts_fail_scoped, arm_prefix_resolve_fail_scoped,
    arm_rollback_cleanup_fail, arm_vector_fail_after, arm_vector_fail_scoped, FaultInjectionArm,
};
pub use operations::{
    base_entity_endpoint_rules, base_entity_rule_allows, endpoint_matches,
    entity_carries_create_payload, entity_key_absence_plan, entity_key_add_plans,
    entity_key_conflict, hex_prefix_to_uuid_pattern, keyed_replay_assertion_plan,
    merge_entry_metadata, same_create_payload, uuid_prefix_bounds, validate_entity_alias,
    ConditionalInsertStage, EdgeEndpointKind, EntityAliasChange, EntityAliasReport,
    EntityCreateSpec, EntityKeyAdd, KeyedEntityCreate, KeyedEntityReload, LinkSpec, NoteCreateSpec,
    NoteSearchHit, NoteSearchOutcome, PendingEntityId, PostCommitDegradation, PrefixScope,
    QueryResult, Resolved, ENTITY_KEY_ABSENCE_LABEL, ENTITY_KEY_ADD_HELD_LABEL,
    ENTITY_KEY_ADD_LIVE_LABEL,
};
pub use pack::{
    resolve_explicit_namespace, CallScope, ChannelIngestCapability, DispatchHook, HandlerDef,
    IdResolutionMode, IngestAuditStore, InterceptedDispatchResult, KindHook, NoteEmbeddingPolicy,
    NoteEmbeddingPolicySpec, NoteKindSpec, NoteLifecycleSpec, NoteUpdateEffect, PackByIdResolver,
    PackFactory, PackInstall, PackLoadError, PackMetadataRegistry, PackPostgresMigration,
    PackPostgresMigrationError, PackRegistration, PackRegistry, PackRuntime,
    PackSchemaCollisionError, PackSchemaPlan, ParamDef, RequestIdentity, RequestScope, SchemaPlan,
    VerbCategory, VerbPresentationPolicy, VerbRegistry, VerbRegistryBuilder, VerifiedActor,
    Visibility, AUDIT_PERSISTENCE_SKIPPED_READ_ONLY,
};
pub use params::{deser_params, deser_params_ref, integer_params_from_whole_floats};
pub use phase_events::{emit_phase_event, is_benign_shutdown_cancellation};
pub use portability::{HeldEntityKey, ImportSummary, KgArchive};
pub use preference_verification::{LegacyPreferenceVerifier, VerifiedModelNetworkAttachment};
pub use presentation::{
    apply_redundancy_drop, micros_to_iso, prepare_format_value, present, present_with_policy,
    render_format, rfc3339_to_utc_micros, OutputFormat, PresentationMode, RedundancyScope,
};
pub use reference_resolution::{
    resolve_reference, resolve_reference_with_entity_type, ReferenceCandidate, ReferenceResolution,
    EXACT_NAME_CONFIDENCE,
};
pub use reference_ring::{ReferenceRing, RingEntry};
pub use registry::{ObjectiveRegistry, RegisteredObjective};
pub use resource::{cpu_delta_us, process_resource_usage, ProcessResourceUsage};
pub use retrieval::{HybridSearchOutcome, RankScoreKind, SearchHit, SearchSignals, SearchSource};
pub use runtime::{
    assert_captured_db_anchor_consistent, assert_db_anchor_consistent, expand_tilde,
    parse_pack_list, resolve_db_anchor, resolve_project_actor_id,
    resolve_project_requires_attributed_actor, runtime_config_from_khive_config, BackendId,
    EntityTypeValidatorFn, KhiveRuntime, NamedVectorIdentity, NamespaceToken, NoteMutationHookFn,
    NoteWriteValidatorFn, OpenedDiagnosticBackend, RuntimeConfig,
};
pub use secret_gate::SecretMatch;
pub use secret_gate_finalizer::{
    EntityCandidateAdmission, EntityCandidateContext, EntityCandidateMutation,
    EntityCandidateOrigin, EntityCandidatePrepared, EntityFinalizationPlan,
};
pub use telemetry_config::{
    TelemetryCarrier, TelemetryChannelConfig, TelemetryConfig, TelemetryFailurePosture,
    TelemetryPolicy,
};
pub use validation::{
    GraphPatch, GraphSnapshot, RuleFn, RuleId, Severity, ValidationContext, ValidationReport,
    ValidationRule, Violation,
};

#[cfg(test)]
mod mount_config_tests;

pub mod mount_config;

pub mod mounted_verb;
