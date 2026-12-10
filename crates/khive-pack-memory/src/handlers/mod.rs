//! Memory verb handlers — split by concern.

mod apply_batch;
#[cfg(test)]
mod cjk_model_weighting_tests;
mod common;
mod feedback;
#[cfg(test)]
mod fresh_tail_tests;
#[cfg(test)]
mod fuse_equivalence_tests;
mod prune;
mod query_ir_adapter;
mod recall;
mod remember;
#[cfg(test)]
mod session_visibility_tests;
mod sub_handlers;
mod supersede_census;
#[cfg(test)]
mod tests;

pub(crate) use common::{
    ann_overfetch_max_rounds, apply_requested_fusion_strategy, validate_memory_type,
    DEFAULT_DECAY_EPISODIC, DEFAULT_DECAY_SEMANTIC, DEFAULT_SALIENCE_EPISODIC,
    DEFAULT_SALIENCE_SEMANTIC,
};
pub use common::{recall_text_terms, TextSnippetPolicy};
pub(crate) use remember::{actor_namespace, remember_write_namespace};
