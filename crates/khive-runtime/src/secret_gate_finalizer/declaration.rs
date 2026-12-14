//! Runtime-owned declaration of finalizer constructor entry points
//! (ADR-115 Amendment 1 §3; executable contract §2).
//!
//! This is the sole admission criterion: a mutation is admission-capable if
//! and only if the final stored entity or note candidate reaches one of the
//! constructors declared below. The acceptance matrix in [`super::matrix`]
//! is generated from this declaration — it must never be hand-maintained in
//! parallel. Curation, atomic-prepare, proposal materialization, knowledge,
//! git, session, MCP direct writes, edge metadata, proposal-only metadata,
//! merge reasons, and embedding-content overrides are deliberately absent:
//! they remain reservation-only and out of the admission surface.

/// The stored substrate a declared constructor produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[allow(dead_code)] // consumed by the execution/outcome increment (step 15)
pub(crate) enum Substrate {
    Entity,
    Note,
}

/// One admission-capable finalizer entry point.
///
/// `id` is the stable, unique identifier used by the generated acceptance
/// matrix and by downstream reachability checks; it is not a wire value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // consumed by the execution/outcome increment (step 15)
pub(crate) struct FinalizerEntryPoint {
    pub(crate) id: &'static str,
    pub(crate) constructor: &'static str,
    pub(crate) mutation: &'static str,
    pub(crate) substrate: Substrate,
    pub(crate) origins: &'static [&'static str],
    /// Whether real runtime routes currently bind this constructor to storage.
    pub(crate) wired: bool,
}

/// The complete, closed set of admission-capable finalizer entry points.
///
/// Exactly six rows, per the executable contract §2 table. Direct
/// code-ingest is an origin of an entity or note row, not a seventh family.
#[allow(dead_code)] // consumed by the execution/outcome increment (step 15)
pub(crate) const FINALIZER_ENTRY_POINTS: &[FinalizerEntryPoint] = &[
    FinalizerEntryPoint {
        id: "entity.create",
        constructor: "entity candidate",
        mutation: "create",
        substrate: Substrate::Entity,
        origins: &["runtime", "code.ingest"],
        wired: true,
    },
    FinalizerEntryPoint {
        id: "entity.update",
        constructor: "entity candidate",
        mutation: "update",
        substrate: Substrate::Entity,
        origins: &["runtime", "code.ingest"],
        wired: true,
    },
    FinalizerEntryPoint {
        id: "entity.bulk",
        constructor: "entity candidate",
        mutation: "bulk",
        substrate: Substrate::Entity,
        origins: &["runtime"],
        wired: true,
    },
    FinalizerEntryPoint {
        id: "note.create",
        constructor: "note candidate",
        mutation: "create",
        substrate: Substrate::Note,
        origins: &["runtime", "code.ingest"],
        wired: false,
    },
    FinalizerEntryPoint {
        id: "note.update",
        constructor: "note candidate",
        mutation: "update",
        substrate: Substrate::Note,
        origins: &["runtime", "code.ingest"],
        wired: false,
    },
    FinalizerEntryPoint {
        id: "note.atomic_message",
        constructor: "note candidate",
        mutation: "atomic message",
        substrate: Substrate::Note,
        origins: &["runtime"],
        wired: false,
    },
];

/// A source-level properties write. Stamp authority belongs only to the
/// opaque finalized-candidate writer; legacy arms retain reservation checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct RouteInventoryEntry {
    pub(crate) id: &'static str,
    /// `crate-name/src/file.rs::enclosing::function`.
    pub(crate) site: &'static str,
    /// Number of syntactic properties-write occurrences at this site.
    pub(crate) expected_writes: usize,
    pub(crate) target: Substrate,
    pub(crate) write_class: WriteClass,
    pub(crate) kind_policy: KindPolicy,
    pub(crate) reservation: Reservation,
    pub(crate) transaction: TransactionOwner,
    pub(crate) stamp: StampCapability,
    pub(crate) family: Option<&'static str>,
    pub(crate) acceptance: Acceptance,
}

/// A write whose table name is supplied through a formatting placeholder.
/// The table expression is not resolved by the source census.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) struct RuntimeTableWriteInventoryEntry {
    pub(crate) site: &'static str,
    pub(crate) expected_writes: usize,
    /// A properties route ID, or an explicit non-properties classification.
    pub(crate) properties_route: Option<&'static str>,
}

pub(crate) const RUNTIME_TABLE_WRITE_INVENTORY: &[RuntimeTableWriteInventoryEntry] = &[
    RuntimeTableWriteInventoryEntry {
        site: "khive-runtime/src/atomic_message.rs::vector_insert_statements_for_substrate",
        expected_writes: 1,
        properties_route: None,
    },
    RuntimeTableWriteInventoryEntry {
        site: "khive-runtime/src/curation/entity_curation.rs::KhiveRuntime::entity_vector_insert_statements",
        expected_writes: 1,
        properties_route: None,
    },
    // Each pack's statements for both stores, its tables named through `{schema}`. They
    // write the pack's own tables and no entity or note properties column.
    RuntimeTableWriteInventoryEntry {
        site: "khive-pack-charter/src/queries.rs::source",
        expected_writes: 15,
        properties_route: None,
    },
    // comm's count includes the Postgres twin of the quarantine readdress update, which sets two
    // fixed note property keys; its SQLite twin is the `comm.quarantine_readdress` route at the
    // same site.
    RuntimeTableWriteInventoryEntry {
        site: "khive-pack-comm/src/queries.rs::source",
        expected_writes: 9,
        properties_route: None,
    },
    RuntimeTableWriteInventoryEntry {
        site: "khive-pack-gtd/src/queries.rs::source",
        expected_writes: 1,
        properties_route: None,
    },
    RuntimeTableWriteInventoryEntry {
        site: "khive-pack-knowledge/src/queries.rs::source",
        expected_writes: 14,
        properties_route: None,
    },
    RuntimeTableWriteInventoryEntry {
        site: "khive-pack-memory/src/queries.rs::source",
        expected_writes: 1,
        properties_route: None,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum WriteClass {
    WholeObject,
    SingleKey { key_path: &'static str },
    FixedKeySet { key_paths: &'static [&'static str] },
    PrivilegedEscape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum KindPolicy {
    KindHookCreate,
    SpecializedWriter,
    UpdateAgainstSnapshot,
    ProposalRevalidate,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Reservation {
    NamedCheck {
        function: &'static str,
        file: &'static str,
    },
    ByConstruction,
    /// The private constructor scanned the complete candidate before stamping.
    FinalizedCandidate,
    PrivilegedEscape,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum TransactionOwner {
    WriterTx,
    WriterTask,
    RunAtomicUnit,
    WithWriter,
    SingleStatement,
    Migration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum StampCapability {
    ReservationOnly,
    AdmissionCapable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Acceptance {
    Test { path: &'static str },
    Missing,
}

/// Source routes known to the signed Amendment 5 census. The source census
/// test below is deliberately closed-world: any still-unlisted production site
/// fails, rather than being inferred into this table.
#[allow(dead_code)]
pub(crate) const ROUTE_INVENTORY: &[RouteInventoryEntry] = &[
    RouteInventoryEntry {
        id: "runtime.finalized.entity",
        site: "khive-runtime/src/secret_gate_finalizer/entity_transaction.rs::PreparedEntityExemption::into_plan",
        expected_writes: 2,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::FinalizedCandidate,
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::AdmissionCapable,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/secret_gate_finalizer/entity_route_tests.rs::declared_entity_routes_persist_stamp_and_one_exact_audit" },
    },
    RouteInventoryEntry {
        id: "runtime.atomic.entity.create",
        site: "khive-runtime/src/atomic_prepare/add_update.rs::add_entity_record_plan",
        expected_writes: 2,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::ProposalRevalidate,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: Some("entity.create"),
        acceptance: Acceptance::Missing,
    },
    RouteInventoryEntry {
        id: "runtime.atomic.entity.update",
        site: "khive-runtime/src/atomic_prepare/add_update.rs::prepare_update_entity_record_with_version_and_type",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::UpdateAgainstSnapshot,
        reservation: Reservation::NamedCheck { function: "prepare_update_entity_with_previous_name", file: "khive-runtime/src/curation/entity_curation.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: Some("entity.update"),
        acceptance: Acceptance::Missing,
    },
    RouteInventoryEntry {
        id: "runtime.canonical.entity.update",
        site: "khive-runtime/src/canonical_apply/entities.rs::materialize",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::UpdateAgainstSnapshot,
        reservation: Reservation::NamedCheck { function: "check_reserved_carry_forward", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/canonical_apply/reserved_property_tests.rs::canonical_update_refuses_manifest_exempt_content_once_the_stamp_drops" },
    },
    RouteInventoryEntry {
        id: "runtime.bulk.entity",
        site: "khive-runtime/src/operations/entity_bulk.rs::bulk_entity_plan",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::KindHookCreate,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTx,
        stamp: StampCapability::ReservationOnly,
        family: Some("entity.bulk"),
        acceptance: Acceptance::Missing,
    },
    RouteInventoryEntry {
        id: "runtime.atomic.note.create",
        site: "khive-runtime/src/atomic_prepare/add_update.rs::prepare_add_note_record",
        expected_writes: 2,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::ProposalRevalidate,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: Some("note.create"),
        acceptance: Acceptance::Missing,
    },
    RouteInventoryEntry {
        id: "runtime.atomic.note.update",
        site: "khive-runtime/src/note_write.rs::KhiveRuntime::materialize_versioned_note_update",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::UpdateAgainstSnapshot,
        reservation: Reservation::NamedCheck { function: "check_reserved_carry_forward", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: Some("note.update"),
        acceptance: Acceptance::Missing,
    },
    RouteInventoryEntry {
        id: "runtime.atomic.message",
        site: "khive-runtime/src/atomic_message.rs::prepare_atomic_note_requests",
        expected_writes: 2,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: Some("note.atomic_message"),
        acceptance: Acceptance::Missing,
    },
    RouteInventoryEntry {
        id: "gtd.transition.statement",
        site: "khive-pack-gtd/src/handlers.rs::gtd_transition_statement",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTx,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-gtd/tests/lifecycle.rs::lifecycle_writes_refuse_a_carried_reserved_property" },
    },
    RouteInventoryEntry {
        id: "schedule.activate",
        site: "khive-pack-schedule/src/handlers.rs::activate_with_creator_provenance",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-schedule/src/handlers.rs::reservation_tests::public_schedule_verbs_refuse_reserved_key_on_staged_row" },
    },
    RouteInventoryEntry {
        id: "comm.heartbeat",
        site: "khive-pack-comm/src/handlers/quarantine_heartbeat.rs::persist_heartbeat",
        expected_writes: 2,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-comm/tests/integration.rs::heartbeat_refuses_carried_reserved_property_without_changing_row" },
    },
    RouteInventoryEntry {
        id: "pending.claim",
        site: "khive-pack-schedule/src/pending_events/receipt.rs::claim_pending_event_inner",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "check_fixed_path_whole_object_snapshot", file: "khive-pack-schedule/src/pending_events/reclaim.rs" },
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-schedule/src/pending_events/legacy_02_tests.rs::whole_object_dispatch_writes_refuse_carried_reserved_property" },
    },
    RouteInventoryEntry {
        id: "pending.corrupt",
        site: "khive-pack-schedule/src/pending_events/reclaim.rs::finalize_corrupt_receipt",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-schedule/src/pending_events/legacy_02_tests.rs::whole_object_dispatch_writes_refuse_carried_reserved_property" },
    },
    RouteInventoryEntry {
        id: "pending.finalize",
        site: "khive-pack-schedule/src/pending_events/reclaim.rs::finalize_firing_event",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-schedule/src/pending_events/legacy_02_tests.rs::whole_object_dispatch_writes_refuse_carried_reserved_property" },
    },
    RouteInventoryEntry {
        id: "pending.invoking",
        site: "khive-pack-schedule/src/pending_events/receipt.rs::mark_dispatch_invoking",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "check_fixed_path_whole_object_snapshot", file: "khive-pack-schedule/src/pending_events/reclaim.rs" },
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-schedule/src/pending_events/legacy_02_tests.rs::whole_object_dispatch_writes_refuse_carried_reserved_property" },
    },
    RouteInventoryEntry {
        id: "pending.outcome",
        site: "khive-pack-schedule/src/pending_events/receipt.rs::persist_dispatch_outcome",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "check_fixed_path_whole_object_snapshot", file: "khive-pack-schedule/src/pending_events/reclaim.rs" },
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-schedule/src/pending_events/legacy_02_tests.rs::whole_object_dispatch_writes_refuse_carried_reserved_property" },
    },
    RouteInventoryEntry {
        id: "pending.requeue",
        site: "khive-pack-schedule/src/pending_events/reclaim.rs::requeue_legacy_claim",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "check_fixed_path_whole_object_snapshot", file: "khive-pack-schedule/src/pending_events/reclaim.rs" },
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-schedule/src/pending_events/legacy_02_tests.rs::whole_object_dispatch_writes_refuse_carried_reserved_property" },
    },
    RouteInventoryEntry {
        id: "pending.lease",
        site: "khive-pack-schedule/src/pending_events/receipt.rs::renew_dispatch_lease",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::SingleKey { key_path: "$.lease_expires_at" },
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::ByConstruction,
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-schedule/src/pending_events/legacy_01_tests.rs::renewable_lease_prevents_live_overrun_reclaim_and_double_dispatch" },
    },
    RouteInventoryEntry {
        id: "code.source.mutate",
        site: "khive-pack-code/src/source_ingest/direct_entity.rs::mutate_entity_with_context",
        expected_writes: 2,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "try_commit_manifest_entity_candidate", file: "khive-runtime/src/secret_gate_finalizer/entity_direct.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-code/src/source_ingest.rs::code_entity_mutation_refuses_reserved_candidate_and_carried_properties" },
    },
    RouteInventoryEntry {
        id: "runtime.trusted_ingest.quarantine_repair",
        site: "khive-runtime/src/operations/quarantine_note_retention.rs::KhiveRuntime::try_repair_quarantined_note_retention",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/operations/quarantine_note_retention.rs::tests::trusted_retention_repair_uses_current_backend_and_preserves_unrelated_properties" },
    },
    RouteInventoryEntry {
        id: "comm.reply.read",
        site: "khive-pack-comm/src/handlers/reply.rs::handle_reply_with_sql",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::SingleKey { key_path: "$.read" },
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::ByConstruction,
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-comm/tests/integration.rs::i113_addressee_reply_succeeds" },
    },
    RouteInventoryEntry {
        id: "comm.read.one",
        site: "khive-pack-comm/src/handlers/read_marking.rs::mark_read_target",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::SingleKey { key_path: "$.read" },
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::ByConstruction,
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-comm/tests/integration.rs::i1797_read_returns_message_and_body_false_keeps_ack_shape" },
    },
    RouteInventoryEntry {
        id: "comm.read.atomic",
        site: "khive-pack-comm/src/handlers/read_marking.rs::mark_read_targets_atomic",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::SingleKey { key_path: "$.read" },
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::ByConstruction,
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-comm/tests/integration.rs::i1387_atomic_mark_read_rolls_back_an_earlier_live_patch" },
    },
    RouteInventoryEntry {
        id: "comm.quarantine_readdress",
        site: "khive-pack-comm/src/queries.rs::source",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::FixedKeySet { key_paths: &["$.to_actor", "$.quarantine_readdressed_from"] },
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::ByConstruction,
        transaction: TransactionOwner::WriterTx,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-comm/tests/quarantine_readdress.rs::a_quarantine_stored_before_the_rule_moves_to_the_configured_actor_once" },
    },
    RouteInventoryEntry {
        id: "gtd.repair",
        site: "khive-pack-gtd/src/repair.rs::checked_update_sql",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-gtd/tests/repair.rs::repair_apply_refuses_a_carried_reserved_property" },
    },
    RouteInventoryEntry {
        id: "schedule.cancel",
        site: "khive-pack-schedule/src/handlers.rs::handle_cancel",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-schedule/src/handlers.rs::reservation_tests::public_cancel_refuses_reserved_key_on_pending_row" },
    },
    RouteInventoryEntry {
        id: "web.get_or_create",
        site: "khive-pack-web/src/entities.rs::get_or_create",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::KindHookCreate,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-web/src/entities.rs::tests::get_or_create_rejects_reserved_properties_before_placeholder_insert" },
    },
    RouteInventoryEntry {
        id: "runtime.tool_registry.retire",
        site: "khive-runtime/src/operations/delete_restore.rs::KhiveRuntime::retire_tool_registry_entity_with_post_commit_report",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-pack-tool/tests/unregister.rs::unregister_refuses_carried_reserved_properties" },
    },
    RouteInventoryEntry {
        id: "curation.entity.update",
        site: "khive-runtime/src/curation/entity_curation.rs::KhiveRuntime::persist_prepared_entity_update_with_required_event",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::UpdateAgainstSnapshot,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: Some("entity.update"),
        acceptance: Acceptance::Test { path: "khive-runtime/src/curation_tests.rs::persist_prepared_entity_update_rejects_reserved_final_object" },
    },
    RouteInventoryEntry {
        id: "curation.outbound.delivery",
        site: "khive-runtime/src/curation/outbound_messages.rs::KhiveRuntime::replace_outbound_message_properties",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::UpdateAgainstSnapshot,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/curation_tests.rs::outbound_property_replacements_refuse_carried_reserved_key" },
    },
    RouteInventoryEntry {
        id: "curation.outbound.owner",
        site: "khive-runtime/src/curation/outbound_messages.rs::KhiveRuntime::replace_outbound_message_properties_as_owner",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::UpdateAgainstSnapshot,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/curation_tests.rs::outbound_property_replacements_refuse_carried_reserved_key" },
    },
    RouteInventoryEntry {
        id: "curation.merge.entity",
        site: "khive-runtime/src/curation/merge_sql.rs::merge_entity_sql",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::UpdateAgainstSnapshot,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WithWriter,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/curation/merge_reservation_tests.rs::merge_reservation_refuses_forged_source_and_target_before_domain_mutation" },
    },
    RouteInventoryEntry {
        id: "curation.merge.note",
        site: "khive-runtime/src/curation/merge_sql.rs::merge_note_sql",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::UpdateAgainstSnapshot,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WithWriter,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/curation/merge_reservation_tests.rs::merge_reservation_refuses_forged_source_and_target_before_domain_mutation" },
    },
    RouteInventoryEntry {
        id: "runtime.keyed_message",
        site: "khive-runtime/src/keyed_message.rs::create_keyed_message_pair_with_extra_statements",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: Some("note.atomic_message"),
        acceptance: Acceptance::Missing,
    },
    RouteInventoryEntry {
        id: "runtime.note_create",
        site: "khive-runtime/src/note_create.rs::prepare_note_create_classified",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::KindHookCreate,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: Some("note.create"),
        acceptance: Acceptance::Test { path: "khive-runtime/src/operations_tests.rs::create_note_rejects_reserved_secret_gate_key" },
    },
    RouteInventoryEntry {
        id: "runtime.note_store.insert_note_if_absent",
        site: "khive-runtime/src/note_store_guard.rs::PolicyEnforcingNoteStore::insert_note_if_absent",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::None,
        reservation: Reservation::NamedCheck { function: "reject_reserved_note_properties", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_store_guard/tests.rs::public_note_store_refuses_reserved_property_on_every_whole_object_route" },
    },
    RouteInventoryEntry {
        id: "runtime.note_store.try_insert_note",
        site: "khive-runtime/src/note_store_guard.rs::PolicyEnforcingNoteStore::try_insert_note",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::None,
        reservation: Reservation::NamedCheck { function: "reject_reserved_note_properties", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_store_guard/tests.rs::public_note_store_refuses_reserved_property_on_every_whole_object_route" },
    },
    RouteInventoryEntry {
        id: "runtime.note_store.replace_note_if_unchanged",
        site: "khive-runtime/src/note_store_guard.rs::PolicyEnforcingNoteStore::replace_note_if_unchanged",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::None,
        reservation: Reservation::NamedCheck { function: "reject_reserved_note_properties", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_store_guard/tests.rs::public_note_store_refuses_reserved_property_on_every_whole_object_route" },
    },
    RouteInventoryEntry {
        id: "runtime.note_store.update_note_properties",
        site: "khive-runtime/src/note_store_guard.rs::PolicyEnforcingNoteStore::update_note_properties",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::None,
        reservation: Reservation::NamedCheck { function: "reject_reserved_note_properties", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_store_guard/tests.rs::public_note_store_refuses_reserved_property_on_every_whole_object_route" },
    },
    RouteInventoryEntry {
        id: "runtime.note_store.upsert_note",
        site: "khive-runtime/src/note_store_guard.rs::PolicyEnforcingNoteStore::upsert_note",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::None,
        reservation: Reservation::NamedCheck { function: "validate_note_upsert", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_store_guard/tests.rs::public_note_store_refuses_reserved_property_on_every_whole_object_route" },
    },
    RouteInventoryEntry {
        id: "runtime.note_store.upsert_notes",
        site: "khive-runtime/src/note_store_guard.rs::PolicyEnforcingNoteStore::upsert_notes",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::None,
        reservation: Reservation::NamedCheck { function: "reject_reserved_note_properties", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_store_guard/tests.rs::public_note_store_refuses_reserved_property_on_every_whole_object_route" },
    },
    RouteInventoryEntry {
        id: "runtime.note_store.set_note_property",
        site: "khive-runtime/src/note_store_guard.rs::PolicyEnforcingNoteStore::set_note_property",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::None,
        reservation: Reservation::NamedCheck { function: "reject_existing_secret_gate_property", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_store_guard/tests.rs::public_note_store_refuses_reserved_property_on_every_whole_object_route" },
    },
    RouteInventoryEntry {
        id: "runtime.note_store.try_patch_note_property",
        site: "khive-runtime/src/note_store_guard.rs::PolicyEnforcingNoteStore::try_patch_note_property",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::None,
        reservation: Reservation::NamedCheck { function: "reject_existing_secret_gate_property", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_store_guard/tests.rs::public_note_store_refuses_reserved_property_on_every_whole_object_route" },
    },
    RouteInventoryEntry {
        id: "runtime.note_store.try_patch_note_properties",
        site: "khive-runtime/src/note_store_guard.rs::PolicyEnforcingNoteStore::try_patch_note_properties",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::None,
        reservation: Reservation::NamedCheck { function: "reject_existing_secret_gate_property", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::SingleStatement,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_store_guard/tests.rs::guarded_property_patch_enforces_public_note_policy" },
    },
    RouteInventoryEntry {
        id: "runtime.note_store.patch_note_property_atomic",
        site: "khive-runtime/src/note_store_guard.rs::PolicyEnforcingNoteStore::patch_note_property_atomic",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::None,
        reservation: Reservation::NamedCheck { function: "check_property_patch_targets", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_store_guard/tests.rs::public_note_store_refuses_reserved_property_on_every_whole_object_route" },
    },
    RouteInventoryEntry {
        id: "runtime.note_patch.with_statements",
        site: "khive-runtime/src/note_patch.rs::KhiveRuntime::patch_note_property_with_statements",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::None,
        reservation: Reservation::NamedCheck { function: "check_property_patch_targets", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_patch_tests.rs::the_public_patch_checks_refuse_before_any_statement_runs" },
    },
    RouteInventoryEntry {
        id: "runtime.try_create_note",
        site: "khive-runtime/src/operations.rs::KhiveRuntime::try_create_note_impl",
        expected_writes: 2,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: Some("note.create"),
        acceptance: Acceptance::Test { path: "khive-runtime/src/operations/tests/try_create_note.rs::try_create_note_rejects_reserved_secret_gate_key" },
    },
    RouteInventoryEntry {
        id: "runtime.try_insert_secondary_quarantine_note",
        site: "khive-runtime/src/operations/quarantine_note_retention.rs::KhiveRuntime::try_insert_secondary_quarantine_note",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: Some("note.create"),
        acceptance: Acceptance::Test { path: "khive-pack-comm/tests/secondary_quarantine_ownership.rs::secondary_quarantine_writer_refuses_reserved_property_before_writes" },
    },
    RouteInventoryEntry {
        id: "runtime.claim_entity",
        site: "khive-runtime/src/operations/entity_create.rs::KhiveRuntime::claim_entity_if_absent",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::KindHookCreate,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: Some("entity.create"),
        acceptance: Acceptance::Missing,
    },
    RouteInventoryEntry {
        id: "runtime.create_entity_inner",
        site: "khive-runtime/src/operations/entity_create.rs::KhiveRuntime::create_entity_with_embedding_report_inner",
        expected_writes: 2,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::KindHookCreate,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: Some("entity.create"),
        acceptance: Acceptance::Test { path: "khive-runtime/src/operations_tests.rs::create_entity_rejects_reserved_secret_gate_key" },
    },
    RouteInventoryEntry {
        id: "runtime.create_note_inner",
        site: "khive-runtime/src/operations.rs::KhiveRuntime::create_note_inner",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::KindHookCreate,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: Some("note.create"),
        acceptance: Acceptance::Test { path: "khive-runtime/src/operations_tests.rs::create_note_rejects_reserved_secret_gate_key" },
    },
    RouteInventoryEntry {
        id: "runtime.create_memory_guarded",
        site: "khive-runtime/src/operations/note_creation.rs::KhiveRuntime::insert_created_memory",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::KindHookCreate,
        reservation: Reservation::NamedCheck { function: "validate_note_upsert", file: "khive-runtime/src/note_store_guard.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: Some("note.create"),
        acceptance: Acceptance::Test { path: "khive-runtime/src/note_creation_tests.rs::guarded_memory_insert_preserves_note_store_policy_checks" },
    },
    RouteInventoryEntry {
        id: "runtime.import.entity",
        site: "khive-runtime/src/portability.rs::KhiveRuntime::import_kg_with_policy",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::KindHookCreate,
        reservation: Reservation::NamedCheck { function: "validate_kg_import", file: "khive-runtime/src/portability.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/portability.rs::tests::import_entity_with_reserved_secret_gate_property_is_rejected" },
    },
    RouteInventoryEntry {
        id: "runtime.import.entity.named",
        site: "khive-runtime/src/portability/names.rs::KhiveRuntime::upsert_archive_entity",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::KindHookCreate,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::RunAtomicUnit,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/portability.rs::tests::keyed_import_entity_with_reserved_secret_gate_property_is_rejected" },
    },
    RouteInventoryEntry {
        id: "vcs.sync.entities",
        site: "khive-vcs/src/sync.rs::upsert_entities",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-vcs/src/sync.rs::direct_entity_upsert_refuses_reserved_properties_before_storage" },
    },
    RouteInventoryEntry {
        id: "kkernel.code_ingest.entity",
        site: "kkernel/src/code_ingest.rs::persist_ingest_entity",
        expected_writes: 1,
        target: Substrate::Entity,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "try_commit_manifest_entity_candidate", file: "khive-runtime/src/secret_gate_finalizer/entity_direct.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: Some("entity.create"),
        acceptance: Acceptance::Test { path: "kkernel/src/code_ingest/tests.rs::direct_ingest_writers_reject_reserved_properties_before_storage" },
    },
    RouteInventoryEntry {
        id: "kkernel.code_ingest.note",
        site: "kkernel/src/code_ingest.rs::persist_ingest_note",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: Some("note.create"),
        acceptance: Acceptance::Test { path: "kkernel/src/code_ingest/tests.rs::direct_ingest_writers_reject_reserved_properties_before_storage" },
    },
    RouteInventoryEntry {
        id: "kkernel.import_notes.note",
        site: "kkernel/src/import_notes.rs::run",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::WholeObject,
        kind_policy: KindPolicy::SpecializedWriter,
        reservation: Reservation::NamedCheck { function: "reject_reserved_secret_gate_property", file: "khive-runtime/src/secret_gate.rs" },
        transaction: TransactionOwner::WriterTask,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "kkernel/src/import_notes.rs::tests::a_row_with_a_runtime_owned_property_key_is_refused_before_any_write" },
    },
    RouteInventoryEntry {
        id: "migration.005.unique_comm_external_id",
        site: "khive-db/sql/005-unique-comm-external-id.sql::statement_1",
        expected_writes: 1,
        target: Substrate::Note,
        write_class: WriteClass::PrivilegedEscape,
        kind_policy: KindPolicy::None,
        reservation: Reservation::PrivilegedEscape,
        transaction: TransactionOwner::Migration,
        stamp: StampCapability::ReservationOnly,
        family: None,
        acceptance: Acceptance::Test { path: "khive-runtime/src/secret_gate_finalizer/route_census.rs::migration_sql_is_inventoried" },
    },
];

/// Existing routes without a real-path acceptance test are explicit debt.
#[allow(dead_code)]
pub(crate) const PINNED_MISSING_ACCEPTANCE: usize = 8;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn declares_exactly_six_entry_points() {
        assert_eq!(FINALIZER_ENTRY_POINTS.len(), 6);
    }

    #[test]
    fn entry_point_ids_are_unique() {
        let ids: BTreeSet<&str> = FINALIZER_ENTRY_POINTS.iter().map(|e| e.id).collect();
        assert_eq!(ids.len(), FINALIZER_ENTRY_POINTS.len());
    }

    #[test]
    fn matches_contract_id_list_exactly() {
        let ids: Vec<&str> = FINALIZER_ENTRY_POINTS.iter().map(|e| e.id).collect();
        assert_eq!(
            ids,
            vec![
                "entity.create",
                "entity.update",
                "entity.bulk",
                "note.create",
                "note.update",
                "note.atomic_message",
            ]
        );
    }

    #[test]
    fn every_finalizer_family_has_a_route() {
        for entry in FINALIZER_ENTRY_POINTS {
            assert!(
                ROUTE_INVENTORY
                    .iter()
                    .any(|route| route.family == Some(entry.id)),
                "{} has no source route",
                entry.id
            );
        }
    }

    #[test]
    fn missing_acceptance_count_is_pinned() {
        assert_eq!(
            ROUTE_INVENTORY
                .iter()
                .filter(|route| route.acceptance == Acceptance::Missing)
                .count(),
            PINNED_MISSING_ACCEPTANCE
        );
    }
}
