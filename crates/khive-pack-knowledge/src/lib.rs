//! pack-knowledge — knowledge corpus verbs for khive.

mod feedback;
pub(crate) mod handlers;
pub(crate) mod knowledge;
mod lint;
mod pack;
mod vocab;

pub use knowledge::sections_index::KnowledgePassageReindexReport;
pub use knowledge::snapshot_invalidation::invalidate_legacy_vamana_snapshots;
pub use pack::KnowledgePack;

use khive_runtime::{KhiveRuntime, NamespaceToken, RuntimeError};
use serde_json::{json, Value};

/// Options for [`reindex_knowledge`].
#[derive(Debug, Clone, Copy)]
pub struct KnowledgeReindexOptions {
    /// Embed atoms (and rebuild the atom Vamana ANN).
    pub atoms: bool,
    /// Embed sections into `knowledge_sections.embedding` (ADR-051).
    pub sections: bool,
    /// Re-embed everything; when false, only fill missing vectors.
    pub drop_existing: bool,
    /// Rebuild the atom Vamana ANN snapshot (only meaningful with `atoms`).
    pub rebuild_ann: bool,
    /// Records per embedding batch.
    pub batch_size: Option<u32>,
}

/// Reindex the knowledge corpus for `token`'s namespace: embed atoms and/or
/// sections with the default embedder and (optionally) rebuild the atom Vamana
/// ANN snapshot.
///
/// Library entry for `kkernel reindex` — callable without an MCP server. Every
/// effect is scoped to `token`'s namespace; the whole-database FTS rebuild is
/// deliberately not an option here but a separate operator entry point,
/// [`rebuild_knowledge_fts_indexes`], so that holding a namespace token never
/// grants a cost that spans every namespace.
///
/// Knowledge is single-model: atom indexing, section indexing, and search all
/// use the default embedder. Returns `{atoms_indexed, sections_indexed, failed,
/// ann_failed, sections_failed, sections_superseded, truncation_by_model}`.
/// `sections_superseded` counts conditional vector writes rejected because the
/// section or its atom changed while embedding was in flight; these are not
/// storage failures.
///
/// Optional progress callbacks receive `(processed, total)` after each batch.
pub async fn reindex_knowledge(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    opts: KnowledgeReindexOptions,
    on_atom_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
    on_section_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
) -> Result<Value, RuntimeError> {
    let mut atoms_indexed = 0u64;
    let mut failed = 0u64;
    let mut ann_failed = false;
    let mut truncation_by_model = serde_json::Map::new();
    if opts.atoms {
        let ann = knowledge::vamana::new_shared();
        let mut params = serde_json::Map::new();
        params.insert("rebuild_ann".into(), Value::Bool(opts.rebuild_ann));
        params.insert("insert_only".into(), Value::Bool(!opts.drop_existing));
        if let Some(bs) = opts.batch_size {
            params.insert("batch_size".into(), Value::from(bs));
        }
        let result = knowledge::KnowledgeHandlers::index(
            runtime,
            token,
            Value::Object(params),
            &ann,
            on_atom_progress,
        )
        .await?;
        atoms_indexed = result.get("indexed").and_then(|n| n.as_u64()).unwrap_or(0);
        failed = result.get("failed").and_then(|n| n.as_u64()).unwrap_or(0);
        ann_failed = result
            .get("ann_failed")
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        truncation_by_model = result
            .get("truncation_by_model")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
    }

    let mut sections_indexed = 0u64;
    let mut sections_failed = 0u64;
    let mut sections_superseded = 0u64;
    let mut passage_coverage = None;
    if opts.sections {
        let batch = opts
            .batch_size
            .map(|b| b as usize)
            .unwrap_or(knowledge::util::DEFAULT_EMBED_BATCH);
        let (indexed, _skipped, superseded, sec_failed, section_truncation) =
            knowledge::sections_index::embed_sections(
                runtime,
                token,
                opts.drop_existing,
                batch,
                on_section_progress,
                None,
            )
            .await?;
        sections_indexed = indexed as u64;
        sections_failed = sec_failed as u64;
        sections_superseded = superseded as u64;
        passage_coverage = Some(
            match knowledge::sections_index::embed_passages(
                runtime,
                token,
                opts.drop_existing,
                batch,
            )
            .await
            {
                Ok(coverage) => coverage,
                Err(error) => {
                    tracing::warn!(%error, "private knowledge passage reindex stopped");
                    KnowledgePassageReindexReport {
                        supported: true,
                        failed: 1,
                        ..Default::default()
                    }
                }
            },
        );
        if section_truncation.any_truncated() {
            let model = runtime.default_embedder_name().to_string();
            let existing = truncation_by_model
                .remove(&model)
                .and_then(|value| {
                    serde_json::from_value::<khive_runtime::retrieval::EmbeddingTruncationReport>(
                        value,
                    )
                    .ok()
                })
                .unwrap_or_default();
            let mut combined: khive_runtime::retrieval::EmbeddingTruncationReport = existing;
            combined.merge(section_truncation);
            truncation_by_model.insert(
                model,
                serde_json::to_value(combined)
                    .expect("EmbeddingTruncationReport serialization cannot fail"),
            );
        }
    }

    let mut report = json!({
        "atoms_indexed": atoms_indexed,
        "sections_indexed": sections_indexed,
        "failed": failed,
        "ann_failed": ann_failed,
        "sections_failed": sections_failed,
        "sections_superseded": sections_superseded,
        "truncation_by_model": truncation_by_model,
    });
    if let Some(coverage) = passage_coverage {
        report["passage_coverage"] = json!(coverage);
    }
    Ok(report)
}

/// Rebuild and rank-1 integrity-check both external-content knowledge FTS
/// indexes (`fts_knowledge`, `fts_sections`).
///
/// Operator entry point for `kkernel reindex --rebuild-fts`. Both indexes are
/// global — they cover every namespace in the database — so this takes no
/// namespace token and is never reachable from a namespace-scoped verb: the
/// `knowledge.index` MCP verb does not accept it, and [`reindex_knowledge`]
/// does not offer it as an option, because neither has per-caller admission
/// control to bound a whole-database cost. The writer batch is atomic, and the
/// returned `{indexes, elapsed_ms, integrity_ok}` reports what the rebuild
/// actually did.
pub async fn rebuild_knowledge_fts_indexes(runtime: &KhiveRuntime) -> Result<Value, RuntimeError> {
    knowledge::index_handler::rebuild_fts_indexes(runtime).await
}
