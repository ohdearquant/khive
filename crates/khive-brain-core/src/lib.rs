//! Brain primitives — Beta posteriors, section types, profile state, weight derivation.

pub mod brain_signal;
pub mod brain_state;
pub mod evidence;
pub mod posterior;
pub mod profile;
pub mod query_class;
pub mod section_state;
pub mod section_type;
pub mod signal;
pub mod tunable;

pub use brain_signal::{entity_signal, is_recall_positive, BrainSignal, ServeAttribution};
pub use brain_state::{
    validate_brain_state_snapshot, validate_brain_state_snapshot_with_capacity, BrainState,
    BrainStateSnapshot,
};
pub use evidence::{EvidenceHalfLifeDays, EvidencePolarity, EvidencePosterior, EvidenceUpdate};
pub use posterior::{BetaPosterior, EntityPosteriors};
pub use profile::{
    resolve_consumer_profile, BalancedRecallSnapshot, BalancedRecallState, ConsumerKind,
    ProfileBinding, ProfileLifecycle, ProfileRecord, LOCAL_FACTOR_MAX, LOCAL_FACTOR_MIN,
};
pub use query_class::{
    compute_query_class, ServeQuery, MAX_RECALL_QUERY_ARRAY_BYTES, MAX_RECALL_QUERY_ARRAY_TERMS,
};
pub use section_state::{
    derive_deterministic_weights, derive_weights, SectionPosteriorSnapshot, SectionPosteriorState,
    DEFAULT_ESS_CAP, DEFAULT_EXPLORATION_EPOCH, DEFAULT_LCB_Z, DEFAULT_SECTION_WEIGHT_FLOOR,
    DEFAULT_TAU_0, DEFAULT_TAU_EXPLOIT,
};
pub use section_type::SectionType;
pub use signal::{FeedbackEventKind, FeedbackSignal};
pub use tunable::{PackTunable, ParameterDef, ParameterSpace};
