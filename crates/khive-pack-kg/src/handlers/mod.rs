//! KG pack verb handlers — split into one file per verb group.

mod apply_changeset;
mod attach;
mod common;
mod context;
mod create;
mod db_diagnostics;
mod get;
mod graph;
mod link;
mod list;
mod merge;
mod message_scope;
mod note_list;
mod params;
mod proposal;
pub use proposal::count_open_proposals;
mod redirect;
mod resolve;
mod scan;
mod search;
mod search_rerank;
mod stats;
mod stream;
mod update;
mod whoami;

pub(crate) use common::{
    canonical_entity_kind, canonical_note_kind, parse_relation, validate_entity_type,
};

/// ADR-099 B3: real `pub` re-export so kkernel's `--atomic` seam validates through the
/// SAME canonical param structs the handlers deserialize, reproducing
/// `#[serde(deny_unknown_fields)]` rejection with no duplicated key list. See
/// `docs/api/entity-kind-validation.md` for the full ADR-099 B3 rationale.
pub use params::{normalize_link_params, DeleteParams, LinkParams, UpdateParams};

/// ADR-099 B3 (findings 1, 3, 4): real `pub` re-export so kkernel's `--atomic` seam
/// resolves kinds/ids and renders results through the exact canonical logic the
/// handlers use, rather than reimplementing it.
pub use common::{
    normalize_entity_timestamps, remap_note_status, resolve_kind_spec, resolve_uuid_unfiltered,
    resolve_uuid_unfiltered_including_deleted, KindSpec,
};
pub use search::{search_rank_fields, SearchOrder, SearchSubstrate, ValidatedSearchRequest};
pub use search_rerank::rerank_entity_candidates;

#[cfg(test)]
pub(crate) use common::{
    ensure_note_kind, normalize_entity_timestamps_array, tags_match_any,
    valid_relations_for_entity_pair, validate_weight, walk_timestamps, ListParams, ProposeParams,
    ReviewParams, SearchParams, WithdrawParams,
};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod stream_tests;

#[cfg(test)]
mod entity_key_tests;

#[cfg(test)]
mod entity_alias_tests;

#[cfg(test)]
mod search_follow_tests;
