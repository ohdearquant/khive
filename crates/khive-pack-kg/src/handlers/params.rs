//! Deserialization structs for KG verb handler parameters.

use serde::{Deserialize, Deserializer};
use serde_json::Value;

// ---- Param structs ----

#[derive(Deserialize)]
pub(crate) struct EdgeSpec {
    pub(crate) target_id: String,
    pub(crate) relation: String,
    pub(crate) weight: Option<f64>,
}

/// A single entry in a bulk `create(items=[...])` request: entity fields
/// when `kind` resolves to an entity kind, note fields when it resolves to a
/// note kind (ADR-023's note-aware bulk create amendment). `name` and
/// `content` are `Option` here: required-ness is substrate-dependent and is
/// enforced after `kind` resolves, in `create.rs`, so a missing-content note
/// item or a missing-name entity item is that item's own indexed failure
/// rather than a whole-request deserialization error. `create.rs` also
/// rejects a field that does not apply to the resolved substrate (an
/// entity-only field on a note item, or vice versa) rather than ignoring it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BulkCreateEntry {
    pub(crate) kind: String,
    // required for an entity item, optional for a note item
    pub(crate) name: Option<String>,
    // entity-only
    pub(crate) entity_kind: Option<String>,
    pub(crate) entity_type: Option<String>,
    pub(crate) description: Option<String>,
    // entity-only: the item's caller key and `on_key` (ADR-221 section 1)
    pub(crate) key: Option<String>,
    pub(crate) on_key: Option<String>,
    // entity-only: caller aliases (ADR-221 section 2)
    pub(crate) aliases: Option<Vec<String>>,
    // note-only
    pub(crate) content: Option<String>,
    pub(crate) note_kind: Option<String>,
    pub(crate) salience: Option<f64>,
    // shared
    pub(crate) properties: Option<Value>,
    pub(crate) tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub(crate) struct CreateParams {
    pub(crate) kind: String,
    pub(crate) entity_type: Option<String>,
    pub(crate) name: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) content: Option<String>,
    pub(crate) salience: Option<f64>,
    pub(crate) annotates: Option<Vec<String>>,
    pub(crate) properties: Option<Value>,
    pub(crate) tags: Option<Vec<String>>,
    pub(crate) skip_dedup_check: Option<bool>,
    pub(crate) edges: Option<Vec<EdgeSpec>>,
    /// Singleton-note-only vector-embedding input override (issue #764). When
    /// present, `content` is still stored/FTS-indexed in full; only the text
    /// sent to the embedder is replaced with this value.
    pub(crate) embedding_content: Option<String>,
    pub(crate) key: Option<String>,
    /// ADR-221 section 1: `"update"` turns a keyed entity create whose
    /// held key carries a different payload into an update of the holder.
    pub(crate) on_key: Option<String>,
    /// ADR-221 section 2: other exact names of the entity. Entities only.
    pub(crate) aliases: Option<Vec<String>>,
    pub(crate) embed: Option<bool>,
    #[serde(
        default,
        deserialize_with = "khive_runtime::note_write::deserialize_optional_fences"
    )]
    pub(crate) fence: Option<khive_runtime::note_write::NoteFences>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GetParams {
    #[serde(default, deserialize_with = "get_fields")]
    pub(crate) fields: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) parse_content: bool,
    pub(crate) id: Option<String>,
    pub(crate) key: Option<String>,
    pub(crate) kind: Option<String>,
    pub(crate) note_kind: Option<String>,
    pub(crate) include_deleted: Option<bool>,
    #[serde(default)]
    pub(crate) hydrate: Vec<String>,
}

// Only omission selects the full record. An explicit null must not widen a read.
fn get_fields<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(de).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListParams {
    #[serde(default)]
    pub(crate) parse_content: bool,
    pub(crate) kind: String,
    pub(crate) limit: Option<u32>,
    pub(crate) offset: Option<u32>,
    pub(crate) entity_kind: Option<String>,
    pub(crate) entity_type: Option<String>,
    pub(crate) tags: Option<Vec<String>>,
    pub(crate) source_id: Option<String>,
    pub(crate) target_id: Option<String>,
    pub(crate) relations: Option<Vec<String>>,
    pub(crate) min_weight: Option<f64>,
    pub(crate) max_weight: Option<f64>,
    /// Keyset cursor for entity, note, and edge lists: the `id` of the last
    /// record (or scan boundary for filtered messages) from the previous
    /// page. An empty string starts cursor mode from the beginning.
    pub(crate) after: Option<String>,
    pub(crate) note_kind: Option<String>,
    #[serde(default)]
    pub(crate) exclude_superseded: bool,
    /// Substrate notes.status selection, separate from workflow status below.
    pub(crate) note_status: Option<khive_storage::note::NoteStatusSelector>,
    pub(crate) status: Option<String>,
    pub(crate) created_by_actor: Option<String>,
    pub(crate) key_prefix: Option<String>,
    pub(crate) after_key: Option<String>,
    pub(crate) created_after: Option<String>,
    pub(crate) updated_after: Option<String>,
    pub(crate) tag_mode: Option<khive_storage::note::NoteTagMode>,
    pub(crate) thread_id: Option<String>,
    pub(crate) direction: Option<String>,
    pub(crate) from: Option<String>,
    pub(crate) to: Option<String>,
    pub(crate) read: Option<bool>,
    #[serde(default)]
    pub(crate) delivered: Option<bool>,
    pub(crate) verb: Option<String>,
    pub(crate) verbs: Option<Vec<String>>,
    pub(crate) outcome: Option<String>,
    pub(crate) actor: Option<String>,
    pub(crate) substrate: Option<String>,
    pub(crate) since: Option<i64>,
    pub(crate) until: Option<i64>,
    pub(crate) event_kind: Option<String>,
    pub(crate) event_kinds: Option<Vec<String>>,
    pub(crate) session_id: Option<String>,
    pub(crate) observed: Option<Vec<String>>,
    pub(crate) selected: Option<Vec<String>>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct StatsParams {}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct WhoamiParams {}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct DbDiagnosticsParams {
    /// Inspect only the opened database that serves this backend name.
    pub(crate) backend: Option<String>,
    /// `false` skips the `dbstat` walk. Requested walks also obey the private snapshot footprint caps.
    pub(crate) size_composition: Option<bool>,
}

/// ADR-099 B3: `pub` so kkernel's `--atomic` seam can deserialize through this same
/// canonical struct, reproducing `deny_unknown_fields` rejection. Fields stay
/// `pub(crate)` — the atomic seam only needs the `Result<_, _>` outcome.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateParams {
    pub(crate) id: String,
    pub(crate) kind: Option<String>,
    pub(crate) name: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_present_value")]
    pub(crate) description: Option<Value>,
    pub(crate) content: Option<String>,
    #[serde(default, deserialize_with = "tri_f64")]
    pub(crate) salience: Option<Option<f64>>,
    #[serde(default, deserialize_with = "tri_f64")]
    pub(crate) decay_factor: Option<Option<f64>>,
    pub(crate) properties: Option<Value>,
    pub(crate) tags: Option<Vec<String>>,
    /// ADR-014 tri-state: absent = unchanged, JSON `null` = explicit clear,
    /// string = set (validated against the kind's registered vocabulary).
    /// Same `Option<Option<T>>` shape as `salience`/`decay_factor` above.
    #[serde(default, deserialize_with = "tri_string")]
    pub(crate) entity_type: Option<Option<String>>,
    pub(crate) relation: Option<String>,
    pub(crate) weight: Option<f64>,
    pub(crate) entity_kind: Option<Value>,
    pub(crate) expected_version: Option<i64>,
    /// ADR-221 section 2: caller aliases to add to and remove from an
    /// entity. `remove_aliases` reaches caller-origin aliases only.
    pub(crate) add_aliases: Option<Vec<String>>,
    pub(crate) remove_aliases: Option<Vec<String>>,
    /// ADR-221 section 3: whether a rename keeps the old name as an alias.
    /// Absent means true.
    pub(crate) keep_old_name: Option<bool>,
    #[serde(
        default,
        deserialize_with = "khive_runtime::note_write::deserialize_optional_fences"
    )]
    pub(crate) fence: Option<khive_runtime::note_write::NoteFences>,
    pub(crate) embed: Option<bool>,
}

/// ADR-099 B3: `pub` for the same reason as `UpdateParams` above — reused
/// by the atomic seam to validate `delete` args.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteParams {
    pub(crate) id: String,
    pub(crate) kind: Option<String>,
    pub(crate) hard: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RestoreParams {
    pub(crate) id: String,
    pub(crate) kind: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScanParams {
    pub(crate) content: String,
    pub(crate) name: Option<String>,
    pub(crate) properties: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MergeParams {
    #[serde(alias = "winner_id", alias = "target_id")]
    pub(crate) into_id: String,
    #[serde(alias = "loser_id", alias = "source_id")]
    pub(crate) from_id: String,
    pub(crate) kind: Option<String>,
    pub(crate) strategy: Option<String>,
    pub(crate) content_strategy: Option<String>,
    pub(crate) dry_run: Option<bool>,
    pub(crate) force: Option<bool>,
    #[allow(dead_code)]
    pub(crate) verbose: Option<bool>,
    pub(crate) reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SearchParams {
    pub(crate) rerank: Option<bool>,
    /// Required, but kept `Option` at the wire boundary so a caller who omits
    /// it entirely gets the enumerated-valid-kinds error from
    /// `missing_kind_error` instead of a raw serde "missing field" message.
    pub(crate) kind: Option<String>,
    pub(crate) query: String,
    pub(crate) text_mode: Option<String>,
    pub(crate) limit: Option<u32>,
    pub(crate) entity_kind: Option<String>,
    pub(crate) entity_type: Option<String>,
    pub(crate) note_kind: Option<String>,
    pub(crate) note_status: Option<khive_storage::note::NoteStatusSelector>,
    pub(crate) include_superseded: Option<bool>,
    pub(crate) properties: Option<Value>,
    pub(crate) tags: Option<Vec<String>>,
    pub(crate) source: Option<String>,
    pub(crate) min_rank_score: Option<f64>,
    pub(crate) min_score: Option<f64>,
    pub(crate) order_by: Option<String>,
    pub(crate) created_after: Option<String>,
    pub(crate) created_before: Option<String>,
    pub(crate) follow: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BulkLinkEntry {
    pub(crate) source_id: String,
    pub(crate) target_id: String,
    pub(crate) relation: String,
    pub(crate) weight: Option<f64>,
    pub(crate) metadata: Option<Value>,
    pub(crate) dependency_kind: Option<String>,
    pub(crate) resurrect: Option<bool>,
}

/// ADR-099 B3: `pub` for the same reason as `UpdateParams` above — reused
/// by the atomic seam to validate `link` args. `BulkLinkEntry` (the type of
/// `links` below) stays `pub(crate)`: the `links` field itself is
/// `pub(crate)`, so it never appears in `LinkParams`'s public surface.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkParams {
    pub(crate) source_id: Option<String>,
    pub(crate) target_id: Option<String>,
    pub(crate) relation: Option<String>,
    pub(crate) weight: Option<f64>,
    pub(crate) metadata: Option<Value>,
    pub(crate) dependency_kind: Option<String>,
    pub(crate) resurrect: Option<bool>,
    pub(crate) verbose: Option<bool>,
    pub(crate) links: Option<Vec<BulkLinkEntry>>,
    pub(crate) atomic: Option<bool>,
}

/// Normalize the singleton link spellings before strict canonical validation,
/// shared with the CLI atomic preparation path.
pub fn normalize_link_params(params: &mut Value) -> Result<(), khive_runtime::RuntimeError> {
    let Some(map) = params.as_object_mut() else {
        return Ok(());
    };
    for (canonical, alias) in [
        ("source_id", "source"),
        ("target_id", "target"),
        ("relation", "kind"),
    ] {
        if map.contains_key(canonical) && map.contains_key(alias) {
            return Err(khive_runtime::RuntimeError::InvalidInput(format!(
                "`{alias}` is an alias for `{canonical}`; supply only one of the two, \
                 even when the values agree"
            )));
        }
        if let Some(value) = map.remove(alias) {
            map.insert(canonical.to_owned(), value);
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NeighborsParams {
    #[serde(alias = "node_id")]
    pub(crate) id: String,
    pub(crate) direction: Option<String>,
    pub(crate) limit: Option<u32>,
    pub(crate) min_weight: Option<f64>,
    pub(crate) relations: Option<Vec<String>>,
    pub(crate) after: Option<String>,
    pub(crate) neighbor_kinds: Option<Vec<String>>,
    pub(crate) projection: Option<NeighborProjection>,
    /// When true, each neighbor in the result carries its `entity_type` field.
    /// Absent or false: result shape is identical to today (no `entity_type` key).
    pub(crate) include_entity_type: Option<bool>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum NeighborProjection {
    Edge,
    Summary,
    Record,
    /// Record plus the neighbor's properties and description and the edge's metadata.
    Full,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TraverseParams {
    #[serde(alias = "ids", alias = "start_ids")]
    pub(crate) roots: Vec<String>,
    pub(crate) max_depth: Option<usize>,
    pub(crate) direction: Option<String>,
    pub(crate) relations: Option<Vec<String>>,
    pub(crate) min_weight: Option<f64>,
    pub(crate) limit: Option<u32>,
    pub(crate) include_roots: Option<bool>,
    /// When true, each path node in the result carries the entity `properties` map.
    /// Absent or false: result shape is identical to today (no `properties` key).
    pub(crate) include_properties: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContextParams {
    pub(crate) query: Option<String>,
    pub(crate) entity_ids: Option<Vec<String>>,
    pub(crate) hops: Option<i64>,
    pub(crate) budget: Option<i64>,
    pub(crate) relations: Option<Vec<String>>,
    pub(crate) direction: Option<String>,
    pub(crate) limit: Option<u32>,
    pub(crate) fanout: Option<u32>,
}

pub(crate) const HARD_CAP: usize = 10_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QueryParams {
    pub(crate) query: String,
    #[serde(default)]
    pub(crate) page_size: Option<usize>,
    /// Deprecated compatibility alias for `page_size`.
    #[serde(default)]
    pub(crate) limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProposeParams {
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) changeset: Value,
    #[serde(default)]
    pub(crate) reviewers: Vec<String>,
    pub(crate) expiry: Option<i64>,
    pub(crate) parent_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewParams {
    pub(crate) id: String,
    pub(crate) decision: String,
    pub(crate) comment: Option<String>,
    pub(crate) max_new_entries: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WithdrawParams {
    pub(crate) id: String,
    pub(crate) rationale: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListProposalsParams {
    #[serde(default, rename = "parse_content")]
    pub(crate) _parse_content: bool,
    pub(crate) status: Option<String>,
    pub(crate) proposer: Option<String>,
    pub(crate) actor: Option<String>,
    pub(crate) limit: Option<u32>,
    pub(crate) offset: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResolveParams {
    pub(crate) refs: Vec<String>,
    pub(crate) kind: Option<String>,
    pub(crate) limit: Option<u32>,
}

fn deserialize_present_value<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

pub(crate) fn tri_f64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Option<f64>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

/// String analog of [`tri_f64`] (ADR-014 patch-style updates): with the
/// struct-level `#[serde(default)]`, an absent key deserializes to `None`
/// (leave unchanged) while a present key keeps its `null`/value distinction
/// as `Some(None)` (explicit clear) / `Some(Some(s))` (set).
pub(crate) fn tri_string<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<Option<String>>, D::Error> {
    Ok(Some(Option::deserialize(d)?))
}

#[cfg(test)]
#[path = "neighbors_params_contract_tests.rs"]
mod neighbors_contract_tests;
