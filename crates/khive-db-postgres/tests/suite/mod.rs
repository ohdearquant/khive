//! Cross-backend storage trait behaviour suite.
//!
//! Every case in this module speaks only to the four core storage traits
//! (`EntityStore`, `NoteStore`, `GraphStore`, `EventStore`) through boxed trait
//! objects. Backend harnesses in `tests/trait_suite.rs` supply concrete stores
//! and classify outcomes.

pub mod entity;
pub mod event;
pub mod graph;
pub mod note;

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use khive_storage::{
    EntityStore, EventStore, GraphStore, LinkId, NoteStore, StorageCapability, StorageError,
    StorageResult,
};
use uuid::Uuid;

/// Primary namespace shared by all four core traits.
pub const TEST_NS: &str = "local";

/// Secondary namespace used to verify namespace isolation.
pub const OTHER_NS: &str = "other";

/// Deterministic identifiers and values shared by backend fixtures for read-only
/// and key/alias cases.
#[derive(Clone, Debug)]
pub struct SeedData {
    // Entities
    pub entity_alpha: Uuid,
    pub entity_beta: Uuid,
    pub entity_gamma: Uuid,
    pub entity_other_ns: Uuid,
    pub entity_deleted: Uuid,

    // Notes
    pub note_alpha: Uuid,
    pub note_beta: Uuid,
    pub note_gamma: Uuid,
    pub note_other_ns: Uuid,
    pub note_deleted: Uuid,

    // Graph nodes & edges
    pub edge_a_to_b: LinkId,
    pub edge_a_to_c: LinkId,
    pub edge_d_to_a: LinkId,
    pub edge_b_to_e: LinkId,
    pub edge_deleted: LinkId,
    pub node_a: Uuid,
    pub node_b: Uuid,
    pub node_c: Uuid,
    pub node_d: Uuid,
    pub node_e: Uuid,

    // Events
    pub event_one: Uuid,
    pub event_two: Uuid,
    pub event_three: Uuid,
    pub event_other_ns: Uuid,
    pub event_session: Uuid,
    pub event_target: Uuid,
}

impl SeedData {
    /// Construct deterministic fixture identifiers with explicit lexical ordering
    /// so tie-breaking assertions are independent of RNG state.
    pub fn deterministic() -> Self {
        Self {
            entity_alpha: Uuid::from_u128(0x0000_0001_0000_4000_8000_0000_0000_0001),
            entity_beta: Uuid::from_u128(0x0000_0001_0000_4000_8000_0000_0000_0002),
            entity_gamma: Uuid::from_u128(0x0000_0001_0000_4000_8000_0000_0000_0003),
            entity_other_ns: Uuid::from_u128(0x0000_0001_0000_4000_8000_0000_0000_0004),
            entity_deleted: Uuid::from_u128(0x0000_0001_0000_4000_8000_0000_0000_0005),

            note_alpha: Uuid::from_u128(0x0000_0002_0000_4000_8000_0000_0000_0001),
            note_beta: Uuid::from_u128(0x0000_0002_0000_4000_8000_0000_0000_0002),
            note_gamma: Uuid::from_u128(0x0000_0002_0000_4000_8000_0000_0000_0003),
            note_other_ns: Uuid::from_u128(0x0000_0002_0000_4000_8000_0000_0000_0004),
            note_deleted: Uuid::from_u128(0x0000_0002_0000_4000_8000_0000_0000_0005),

            edge_a_to_b: LinkId(Uuid::from_u128(0x0000_0003_0000_4000_8000_0000_0000_0001)),
            edge_a_to_c: LinkId(Uuid::from_u128(0x0000_0003_0000_4000_8000_0000_0000_0002)),
            edge_d_to_a: LinkId(Uuid::from_u128(0x0000_0003_0000_4000_8000_0000_0000_0003)),
            edge_b_to_e: LinkId(Uuid::from_u128(0x0000_0003_0000_4000_8000_0000_0000_0004)),
            edge_deleted: LinkId(Uuid::from_u128(0x0000_0003_0000_4000_8000_0000_0000_0005)),
            node_a: Uuid::from_u128(0x0000_0004_0000_4000_8000_0000_0000_0001),
            node_b: Uuid::from_u128(0x0000_0004_0000_4000_8000_0000_0000_0002),
            node_c: Uuid::from_u128(0x0000_0004_0000_4000_8000_0000_0000_0003),
            node_d: Uuid::from_u128(0x0000_0004_0000_4000_8000_0000_0000_0004),
            node_e: Uuid::from_u128(0x0000_0004_0000_4000_8000_0000_0000_0005),

            event_one: Uuid::from_u128(0x0000_0005_0000_4000_8000_0000_0000_0001),
            event_two: Uuid::from_u128(0x0000_0005_0000_4000_8000_0000_0000_0002),
            event_three: Uuid::from_u128(0x0000_0005_0000_4000_8000_0000_0000_0003),
            event_other_ns: Uuid::from_u128(0x0000_0005_0000_4000_8000_0000_0000_0004),
            event_session: Uuid::from_u128(0x0000_0006_0000_4000_8000_0000_0000_0001),
            event_target: Uuid::from_u128(0x0000_0006_0000_4000_8000_0000_0000_0002),
        }
    }
}

pub type BoxFuture = Pin<Box<dyn Future<Output = StorageResult<()>> + Send>>;

pub type EntityCaseFn = fn(Box<dyn EntityStore>) -> BoxFuture;
pub type SeededEntityCaseFn = fn(Box<dyn EntityStore>, SeedData) -> BoxFuture;
pub type NoteCaseFn = fn(Box<dyn NoteStore>) -> BoxFuture;
pub type SeededNoteCaseFn = fn(Box<dyn NoteStore>, SeedData) -> BoxFuture;
pub type GraphCaseFn = fn(Box<dyn GraphStore>) -> BoxFuture;
pub type SeededGraphCaseFn = fn(Box<dyn GraphStore>, SeedData) -> BoxFuture;
pub type EventCaseFn = fn(Box<dyn EventStore>) -> BoxFuture;
pub type SeededEventCaseFn = fn(Box<dyn EventStore>, SeedData) -> BoxFuture;

/// Dispatch shape of a single trait behaviour case.
pub enum CaseKind {
    Entity(EntityCaseFn),
    SeededEntity(SeededEntityCaseFn),
    Note(NoteCaseFn),
    SeededNote(SeededNoteCaseFn),
    Graph(GraphCaseFn),
    SeededGraph(SeededGraphCaseFn),
    Event(EventCaseFn),
    SeededEvent(SeededEventCaseFn),
}

impl CaseKind {
    /// Whether the backend harness should pre-populate [`SeedData`] rows before
    /// constructing the boxed store for this case.
    pub fn needs_seed(&self) -> bool {
        matches!(
            self,
            Self::SeededEntity(_)
                | Self::SeededNote(_)
                | Self::SeededGraph(_)
                | Self::SeededEvent(_)
        )
    }
}

/// One named behaviour case in the cross-backend suite.
pub struct SuiteCase {
    pub name: &'static str,
    pub kind: CaseKind,
}

/// Outcome of executing one behaviour case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CaseOutcome {
    Passed,
    Unserved {
        capability: StorageCapability,
        operation: String,
    },
    Failed(String),
}

/// Named outcome of one case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaseResult {
    pub name: &'static str,
    pub outcome: CaseOutcome,
}

/// Aggregated outcomes for one backend run.
#[derive(Clone, Debug)]
pub struct SuiteReport {
    pub backend: &'static str,
    pub results: Vec<CaseResult>,
}

impl SuiteReport {
    pub fn new(backend: &'static str) -> Self {
        Self {
            backend,
            results: Vec::new(),
        }
    }

    pub fn push(&mut self, name: &'static str, outcome: CaseOutcome) {
        self.results.push(CaseResult { name, outcome });
    }

    pub fn passed_count(&self) -> usize {
        self.results
            .iter()
            .filter(|r| matches!(r.outcome, CaseOutcome::Passed))
            .count()
    }

    pub fn unserved(&self) -> Vec<(&'static str, StorageCapability, &str)> {
        self.results
            .iter()
            .filter_map(|r| match &r.outcome {
                CaseOutcome::Unserved {
                    capability,
                    operation,
                } => Some((r.name, *capability, operation.as_str())),
                _ => None,
            })
            .collect()
    }

    pub fn failed(&self) -> Vec<(&'static str, &str)> {
        self.results
            .iter()
            .filter_map(|r| match &r.outcome {
                CaseOutcome::Failed(msg) => Some((r.name, msg.as_str())),
                _ => None,
            })
            .collect()
    }
}

impl fmt::Display for SuiteReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let passed = self.passed_count();
        let unserved = self.unserved();
        let failed = self.failed();
        writeln!(
            f,
            "=== trait suite ({}): {} total, {} passed, {} unserved, {} failed ===",
            self.backend,
            self.results.len(),
            passed,
            unserved.len(),
            failed.len()
        )?;
        if !unserved.is_empty() {
            writeln!(f, "unserved cases ({}):", unserved.len())?;
            for (name, capability, operation) in &unserved {
                writeln!(f, "  [unserved] {name} ({capability:?}::{operation})")?;
            }
        }
        if !failed.is_empty() {
            writeln!(f, "failed cases ({}):", failed.len())?;
            for (name, reason) in &failed {
                writeln!(f, "  [failed] {name}: {reason}")?;
            }
        }
        Ok(())
    }
}

/// Classify a spawned case task's outcome.
///
/// A named [`StorageError::Unsupported`] refusal becomes [`CaseOutcome::Unserved`];
/// any other error or assertion panic becomes [`CaseOutcome::Failed`].
pub fn classify_result(outcome: Result<StorageResult<()>, tokio::task::JoinError>) -> CaseOutcome {
    match outcome {
        Ok(Ok(())) => CaseOutcome::Passed,
        Ok(Err(StorageError::Unsupported {
            capability,
            operation,
            ..
        })) if !operation.is_empty() => CaseOutcome::Unserved {
            capability,
            operation: operation.into_owned(),
        },
        Ok(Err(error)) => CaseOutcome::Failed(format!("unexpected storage error: {error}")),
        Err(join_error) => {
            if join_error.is_panic() {
                let payload = join_error.into_panic();
                let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                    (*s).to_owned()
                } else if let Some(s) = payload.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "panic with non-string payload".to_owned()
                };
                CaseOutcome::Failed(format!("assertion failed: {msg}"))
            } else {
                CaseOutcome::Failed(format!("task failed: {join_error}"))
            }
        }
    }
}

/// Every behaviour case across the four storage traits, in stable order.
pub fn all_cases() -> Vec<SuiteCase> {
    vec![
        // EntityStore
        SuiteCase {
            name: "entity::create_get_update_delete",
            kind: CaseKind::Entity(|s| Box::pin(entity::create_get_update_delete(s))),
        },
        SuiteCase {
            name: "entity::batch_upsert_and_count",
            kind: CaseKind::Entity(|s| Box::pin(entity::batch_upsert_and_count(s))),
        },
        SuiteCase {
            name: "entity::query_filters_ordering_and_pagination",
            kind: CaseKind::Entity(|s| Box::pin(entity::query_filters_ordering_and_pagination(s))),
        },
        SuiteCase {
            name: "entity::get_missing_id",
            kind: CaseKind::Entity(|s| Box::pin(entity::get_missing_id(s))),
        },
        SuiteCase {
            name: "entity::get_including_deleted_missing_id",
            kind: CaseKind::Entity(|s| Box::pin(entity::get_including_deleted_missing_id(s))),
        },
        SuiteCase {
            name: "entity::delete_missing_id",
            kind: CaseKind::Entity(|s| Box::pin(entity::delete_missing_id(s))),
        },
        SuiteCase {
            name: "entity::seeded_get_live_with_aliases",
            kind: CaseKind::SeededEntity(|s, seed| {
                Box::pin(entity::seeded_get_live_with_aliases(s, seed))
            }),
        },
        SuiteCase {
            name: "entity::seeded_get_soft_deleted",
            kind: CaseKind::SeededEntity(|s, seed| {
                Box::pin(entity::seeded_get_soft_deleted(s, seed))
            }),
        },
        SuiteCase {
            name: "entity::seeded_key_lookup",
            kind: CaseKind::SeededEntity(|s, seed| Box::pin(entity::seeded_key_lookup(s, seed))),
        },
        SuiteCase {
            name: "entity::seeded_taken_keys",
            kind: CaseKind::SeededEntity(|s, seed| Box::pin(entity::seeded_taken_keys(s, seed))),
        },
        SuiteCase {
            name: "entity::seeded_alias_lookup",
            kind: CaseKind::SeededEntity(|s, seed| Box::pin(entity::seeded_alias_lookup(s, seed))),
        },
        SuiteCase {
            name: "entity::seeded_query_ordering_and_pagination",
            kind: CaseKind::SeededEntity(|s, seed| {
                Box::pin(entity::seeded_query_ordering_and_pagination(s, seed))
            }),
        },
        // NoteStore
        SuiteCase {
            name: "note::create_get_update_delete",
            kind: CaseKind::Note(|s| Box::pin(note::create_get_update_delete(s))),
        },
        SuiteCase {
            name: "note::keys_assign_and_lookup",
            kind: CaseKind::Note(|s| Box::pin(note::keys_assign_and_lookup(s))),
        },
        SuiteCase {
            name: "note::query_filters_ordering_and_pagination",
            kind: CaseKind::Note(|s| Box::pin(note::query_filters_ordering_and_pagination(s))),
        },
        SuiteCase {
            name: "note::missing_id_outcomes_and_errors",
            kind: CaseKind::Note(|s| Box::pin(note::missing_id_outcomes_and_errors(s))),
        },
        SuiteCase {
            name: "note::seeded_reads_and_key_lookup",
            kind: CaseKind::SeededNote(|s, seed| {
                Box::pin(note::seeded_reads_and_key_lookup(s, seed))
            }),
        },
        // GraphStore
        SuiteCase {
            name: "graph::edge_create_get_update_delete",
            kind: CaseKind::Graph(|s| Box::pin(graph::edge_create_get_update_delete(s))),
        },
        SuiteCase {
            name: "graph::edge_queries_ordering_and_pagination",
            kind: CaseKind::Graph(|s| Box::pin(graph::edge_queries_ordering_and_pagination(s))),
        },
        SuiteCase {
            name: "graph::neighbors_and_traversal",
            kind: CaseKind::Graph(|s| Box::pin(graph::neighbors_and_traversal(s))),
        },
        SuiteCase {
            name: "graph::missing_id_outcomes",
            kind: CaseKind::Graph(|s| Box::pin(graph::missing_id_outcomes(s))),
        },
        SuiteCase {
            name: "graph::seeded_reads_and_neighbors",
            kind: CaseKind::SeededGraph(|s, seed| {
                Box::pin(graph::seeded_reads_and_neighbors(s, seed))
            }),
        },
        SuiteCase {
            name: "graph::seeded_guarded_observed_upsert",
            kind: CaseKind::SeededGraph(|s, seed| {
                Box::pin(graph::seeded_guarded_observed_upsert(s, seed))
            }),
        },
        // EventStore
        SuiteCase {
            name: "event::append_and_get",
            kind: CaseKind::Event(|s| Box::pin(event::append_and_get(s))),
        },
        SuiteCase {
            name: "event::batch_append_query_ordering_and_pagination",
            kind: CaseKind::Event(|s| {
                Box::pin(event::batch_append_query_ordering_and_pagination(s))
            }),
        },
        SuiteCase {
            name: "event::get_missing_id",
            kind: CaseKind::Event(|s| Box::pin(event::get_missing_id(s))),
        },
        SuiteCase {
            name: "event::seeded_reads_and_queries",
            kind: CaseKind::SeededEvent(|s, seed| {
                Box::pin(event::seeded_reads_and_queries(s, seed))
            }),
        },
    ]
}
