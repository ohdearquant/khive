//! Index handler: embed atoms and build/persist the Vamana ANN index.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{json, Value};

use khive_runtime::{KhiveRuntime, NamespaceToken, RuntimeError};
use khive_storage::types::{SqlStatement, SqlValue, VectorRecord};
use khive_storage::SqlAccess;
use khive_types::SubstrateKind;

use super::schema::{Atom, IndexParams};
use super::util::{
    atom_embed_text, atom_from_row, deser, row_i64, row_str, sql_err, DEFAULT_EMBED_BATCH,
};
use super::vamana;
use super::KnowledgeHandlers;
use crate::queries::{self, Query};

enum IndexAtoms {
    Explicit(Vec<Atom>),
    CatalogueIds(Vec<String>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct IndexCursor {
    pub(super) created_at: i64,
    pub(super) id: String,
}

pub(super) struct CataloguePage {
    pub(super) ids: Vec<String>,
    pub(super) cursor: Option<IndexCursor>,
    pub(super) raw_len: usize,
}

/// Read one short-lived page in the catalogue's `(created_at, id)` order.
/// Advance past the last raw row even when that row cannot decode as an atom.
/// Continuously live rows with unchanged ordering keys are visited once. Rows
/// created, deleted or restored during traversal may or may not be visited. A
/// namespace move counts as leaving or entering the namespace and has the same
/// may-or-may-not guarantee.
#[cfg(test)]
pub(super) async fn read_catalogue_page(
    runtime: &KhiveRuntime,
    namespace: &str,
    batch_size: usize,
    cursor: Option<&IndexCursor>,
) -> Result<CataloguePage, RuntimeError> {
    read_catalogue_page_with_sql(runtime.sql().as_ref(), namespace, batch_size, cursor).await
}

pub(super) async fn read_catalogue_page_with_sql(
    sql: &dyn SqlAccess,
    namespace: &str,
    batch_size: usize,
    cursor: Option<&IndexCursor>,
) -> Result<CataloguePage, RuntimeError> {
    let dialect = sql.dialect();
    let mut params = vec![
        SqlValue::Text(namespace.to_owned()),
        SqlValue::Integer(batch_size as i64),
    ];
    let query = if let Some(cursor) = cursor {
        params.push(SqlValue::Integer(cursor.created_at));
        params.push(SqlValue::Text(cursor.id.clone()));
        Query::IndexAtomAfter
    } else {
        Query::IndexAtomPage
    };
    let mut reader = sql
        .reader()
        .await
        .map_err(|e| sql_err("index page reader", e))?;
    let rows = reader
        .query_all(queries::statement(query, dialect, params))
        .await
        .map_err(|e| sql_err("index page", e))?;
    drop(reader);
    let cursor = rows
        .last()
        .map(|row| {
            let created_at = row_i64(row, "created_at")
                .ok_or_else(|| sql_err("index page cursor", "missing raw creation timestamp"))?;
            let id = row_str(row, "id")
                .ok_or_else(|| sql_err("index page cursor", "missing raw atom ID"))?;
            Ok::<_, RuntimeError>(IndexCursor { created_at, id })
        })
        .transpose()?;
    let ids = rows
        .iter()
        .filter_map(|row| {
            atom_from_row(row)?;
            row_str(row, "id")
        })
        .collect();
    Ok(CataloguePage {
        ids,
        cursor,
        raw_len: rows.len(),
    })
}

impl KnowledgeHandlers {
    pub(crate) async fn index(
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        params: Value,
        ann: &vamana::SharedAnn,
        on_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
    ) -> Result<Value, RuntimeError> {
        Self::index_with_sql(runtime, token, params, ann, on_progress, runtime.sql()).await
    }

    pub(crate) async fn index_with_sql(
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        params: Value,
        ann: &vamana::SharedAnn,
        on_progress: Option<&(dyn Fn(u64, u64) + Send + Sync)>,
        sql: Arc<dyn SqlAccess>,
    ) -> Result<Value, RuntimeError> {
        let p: IndexParams = deser(params)?;
        let rebuild_ann = p.rebuild_ann.unwrap_or(false);
        let ns = token.namespace().as_str().to_owned();
        let dialect = sql.dialect();

        let default_model_name = runtime.default_embedder_name();
        if default_model_name.is_empty() {
            return Ok(json!({
                "indexed": 0,
                "skipped": 0,
                "failed": 0,
                "total": 0,
                "reason": "no embedding model configured",
            }));
        }
        queries::refuse_unsupported_on_postgres(
            dialect,
            "knowledge.index",
            "sqlite-vec atom vector tables and Vamana ANN snapshots are not available on Postgres",
        )?;
        let batch_size = p.batch_size.unwrap_or(DEFAULT_EMBED_BATCH).clamp(1, 1000);
        // insert_only is accepted for API compatibility but no longer drives a
        // pre-delete loop: SqliteVecStore::insert atomically replaces via its own
        // transacted DELETE+INSERT regardless of this flag.
        let _insert_only = p.insert_only.unwrap_or(false);

        let atoms = if let Some(ref ids) = p.ids {
            let mut out = Vec::with_capacity(ids.len());
            let mut reader = sql.reader().await.map_err(|e| sql_err("index reader", e))?;
            for id_or_slug in ids {
                let row = reader
                    .query_row(queries::statement(
                        Query::IndexAtomTarget,
                        dialect,
                        vec![
                            SqlValue::Text(ns.clone()),
                            SqlValue::Text(id_or_slug.clone()),
                        ],
                    ))
                    .await
                    .map_err(|e| sql_err("index atom lookup", e))?;
                if let Some(r) = row {
                    if let Some(a) = atom_from_row(&r) {
                        out.push(a);
                    }
                }
            }
            IndexAtoms::Explicit(out)
        } else {
            let mut out = Vec::new();
            let mut cursor = None;
            loop {
                let page =
                    read_catalogue_page_with_sql(sql.as_ref(), &ns, batch_size, cursor.as_ref())
                        .await?;
                // Only IDs survive this page; payloads are reloaded before embedding.
                out.extend(page.ids);
                if page.raw_len < batch_size {
                    break;
                }
                cursor = page.cursor;
            }
            IndexAtoms::CatalogueIds(out)
        };

        let total = match &atoms {
            IndexAtoms::Explicit(atoms) => atoms.len(),
            IndexAtoms::CatalogueIds(ids) => ids.len(),
        };
        #[cfg(test)]
        if matches!(&atoms, IndexAtoms::CatalogueIds(_)) {
            super::index_catalogue_tests::after_capture().await;
        }
        let mut indexed = 0usize;
        let mut skipped = 0usize;
        let mut failed = 0usize;
        let mut truncation_by_model =
            BTreeMap::<String, khive_runtime::retrieval::EmbeddingTruncationReport>::new();

        if let Some(cb) = on_progress {
            cb(0, total as u64);
        }

        for start in (0..total).step_by(batch_size) {
            let end = (start + batch_size).min(total);
            let reloaded;
            let chunk: &[Atom] = match &atoms {
                IndexAtoms::Explicit(atoms) => &atoms[start..end],
                IndexAtoms::CatalogueIds(ids) => {
                    let rows = match async {
                        let mut reader = sql
                            .reader()
                            .await
                            .map_err(|e| sql_err("index page reader", e))?;
                        reader
                            .query_all(queries::statement(
                                Query::IndexAtomBatch,
                                dialect,
                                vec![
                                    SqlValue::Text(ns.clone()),
                                    SqlValue::Text(json!(&ids[start..end]).to_string()),
                                ],
                            ))
                            .await
                            .map_err(|e| sql_err("index page", e))
                    }
                    .await
                    {
                        Ok(rows) => rows,
                        Err(error) => {
                            if indexed > 0 {
                                vamana::invalidate_snapshot(runtime, &ns).await;
                                vamana::clear_namespace(ann, &ns).await;
                            }
                            return Err(error);
                        }
                    };
                    reloaded = rows.iter().filter_map(atom_from_row).collect::<Vec<_>>();
                    skipped += (end - start).saturating_sub(reloaded.len());
                    reloaded.as_slice()
                }
            };
            let mut staged: Vec<(uuid::Uuid, String)> = Vec::with_capacity(chunk.len());
            for atom in chunk {
                let text = atom_embed_text(atom);
                if text.trim().is_empty() {
                    skipped += 1;
                    continue;
                }
                staged.push((atom.id, text));
            }
            if staged.is_empty() {
                if let Some(cb) = on_progress {
                    cb(end as u64, total as u64);
                }
                continue;
            }

            let texts: Vec<String> = staged.iter().map(|(_, text)| text.clone()).collect();

            // Track which atoms in this chunk had their vector persisted, so a
            // failed insert is reported as `failed` rather than silently counted
            // as `indexed`. A failed vector write means recall cannot retrieve
            // that atom — that is a failure, not a success.
            //
            // No pre-delete loop: SqliteVecStore::insert_batch wraps each record's
            // own DELETE+INSERT in a savepoint, so a failed INSERT rolls back only
            // that record's DELETE and the prior vector survives (no-worse-than-
            // stale). A separate pre-delete committed before insert would
            // re-introduce the stranding window.
            // Knowledge retrieval embeds and probes only the default model. Keep
            // atom indexing on that same model so every vector written has a read
            // path; secondary-model fan-out belongs with model-aware retrieval.
            // Await in the dispatch task so usage accounting observes the work.
            let outcome =
                embed_and_insert_default_model(runtime, token, default_model_name, &staged, &texts)
                    .await;
            indexed += outcome.affected as usize;
            failed += outcome.failed as usize;
            truncation_by_model
                .entry(default_model_name.to_string())
                .or_default()
                .merge(outcome.truncation);

            if let Some(cb) = on_progress {
                cb(end as u64, total as u64);
            }
        }

        // Any vector write invalidates the existing snapshot — the corpus has changed.
        if indexed > 0 {
            vamana::invalidate_snapshot(runtime, &ns).await;
            vamana::clear_namespace(ann, &ns).await;
        }

        let mut ann_count: Option<usize> = None;
        let mut ann_failed = false;
        let is_full_corpus = p.ids.is_none();
        if rebuild_ann && is_full_corpus && indexed > 0 {
            if let Some(cb) = on_progress {
                cb(total as u64, total as u64);
            }
            let model_name = runtime.default_embedder_name();
            // Capture the namespace's write-generation floor before scanning the
            // corpus, mirroring `ensure_ann_for_model`'s `target_generation` capture
            // (PR #815); `install_if_fresher` then fences this direct
            // rebuild insertion with the same generation check the warm path uses,
            // instead of the old presence-only `insert_ann_if_absent`.
            let build_generation = vamana::current_generation(ann, &ns);
            let key = vamana::AnnKey::new(&ns, model_name);
            let scan_authority = match vamana::prepare_full_corpus_scan(runtime, ann, &key).await {
                Ok(authority) => Some(authority),
                Err(e) => {
                    tracing::error!(error = %e, "failed to establish Vamana full-scan authority");
                    ann_failed = true;
                    None
                }
            };
            // Build from the shared corpus scan (ORDER BY subject_id) so the persisted
            // v2 content_hash matches the warm-path live_content_hash. Building from
            // atom-iteration order persists a hash the warm path always reads as stale.
            if let Some(scan_authority) = scan_authority {
                match vamana::load_and_build_from_vector_store(runtime, token, model_name).await {
                    Ok(Some(bridge)) => {
                        let n = bridge.num_vectors();
                        ann_count = Some(n);
                        let published = vamana::checkpoint_raise_compact_readopt(
                            runtime,
                            ann,
                            &key,
                            bridge,
                            build_generation,
                            scan_authority,
                        )
                        .await;
                        if published {
                            eprintln!("  Vamana ANN built ({n} vectors)");
                        } else {
                            tracing::warn!(
                                "Vamana ANN publication was fenced; retrying on the next rebuild"
                            );
                            ann_failed = true;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        tracing::error!(error = %e, "failed to build Vamana ANN index");
                        eprintln!("  Vamana ANN build failed: {e}");
                        ann_failed = true;
                    }
                }
            }
        }

        Ok(json!({
            "indexed": indexed,
            "skipped": skipped,
            "failed": failed,
            "total": total,
            "ann_vectors": ann_count,
            "ann_failed": ann_failed,
            "truncation_by_model": truncation_by_model,
        }))
    }
}

/// Rebuild both external-content FTS indexes and verify that each one matches
/// its content object. The writer batch is atomic: callers never receive a
/// successful repair acknowledgement after only one index was rebuilt.
///
/// Not reachable from the `knowledge.index` MCP verb: rebuilding both indexes
/// touches the whole database regardless of the caller's namespace, so the
/// only entry point is the `kkernel reindex` operator CLI, via
/// [`crate::rebuild_knowledge_fts_indexes`]. The returned value reports what the rebuild
/// actually did — index names, wall time, and the integrity-check outcome —
/// so that CLI path never has to promise a rebuild happened without evidence.
pub(crate) async fn rebuild_fts_indexes(runtime: &KhiveRuntime) -> Result<Value, RuntimeError> {
    rebuild_fts_indexes_with_sql(runtime.sql().as_ref()).await
}

pub(crate) async fn rebuild_fts_indexes_with_sql(
    sql: &dyn SqlAccess,
) -> Result<Value, RuntimeError> {
    queries::refuse_unsupported_on_postgres(
        sql.dialect(),
        "knowledge.rebuild_fts_indexes",
        "SQLite FTS5 external-content indexes (fts_knowledge, fts_sections) do not exist on Postgres",
    )?;
    let start = std::time::Instant::now();
    let mut writer = sql
        .writer()
        .await
        .map_err(|e| sql_err("knowledge FTS rebuild writer", e))?;
    writer
        .execute_batch(vec![
            SqlStatement {
                sql: khive_runtime::sql!("knowledge_fts_rebuild").into(),
                params: vec![],
                label: Some("knowledge.index.fts_knowledge.rebuild".into()),
            },
            SqlStatement {
                sql: khive_runtime::sql!("knowledge_sections_fts_rebuild").into(),
                params: vec![],
                label: Some("knowledge.index.fts_sections.rebuild".into()),
            },
            SqlStatement {
                sql: khive_runtime::sql!("knowledge_fts_integrity_check").into(),
                params: vec![],
                label: Some("knowledge.index.fts_knowledge.integrity".into()),
            },
            SqlStatement {
                sql: khive_runtime::sql!("knowledge_sections_fts_integrity_check").into(),
                params: vec![],
                label: Some("knowledge.index.fts_sections.integrity".into()),
            },
        ])
        .await
        .map_err(|e| sql_err("knowledge FTS rebuild", e))?;
    // The writer batch above is one atomic transaction (ADR-067 Component A):
    // either both rebuild statements AND both rank-1 integrity checks
    // succeeded, or the whole thing rolled back and the `?` above already
    // returned. Reaching this line therefore means integrity passed for both.
    Ok(json!({
        "indexes": ["fts_knowledge", "fts_sections"],
        "elapsed_ms": start.elapsed().as_millis() as u64,
        "integrity_ok": true,
    }))
}

/// One default-model indexing outcome, counted in vectors.
struct ModelIndexOutcome {
    affected: u64,
    failed: u64,
    truncation: khive_runtime::retrieval::EmbeddingTruncationReport,
}

/// Embed one chunk's staged atoms with the default model and batch-insert the
/// resulting vectors. Knowledge search has no model selector or multi-model
/// fusion, so this helper deliberately cannot target a secondary model.
async fn embed_and_insert_default_model(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    model_name: &str,
    staged: &[(uuid::Uuid, String)],
    texts: &[String],
) -> ModelIndexOutcome {
    let outcomes = match runtime
        .embed_document_batch_with_model_outcomes(model_name, texts)
        .await
    {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(
                batch_size = staged.len(),
                error = %e,
                "embed_batch failed; atoms cannot be recalled until reindexed"
            );
            return ModelIndexOutcome {
                affected: 0,
                failed: staged.len() as u64,
                truncation: Default::default(),
            };
        }
    };
    if outcomes.len() != staged.len() {
        tracing::warn!(
            expected = staged.len(),
            got = outcomes.len(),
            "embed_batch returned wrong number of vectors; atoms cannot be recalled until reindexed"
        );
        return ModelIndexOutcome {
            affected: 0,
            failed: staged.len() as u64,
            truncation: Default::default(),
        };
    }

    let mut truncation = khive_runtime::retrieval::EmbeddingTruncationReport::default();
    for outcome in &outcomes {
        truncation.observe(outcome);
    }

    let vectors = match runtime.vectors_for_model(token, model_name) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "knowledge vector store unavailable");
            return ModelIndexOutcome {
                affected: 0,
                failed: staged.len() as u64,
                truncation,
            };
        }
    };

    let ns_str = token.namespace().as_str().to_string();
    let records: Vec<VectorRecord> = staged
        .iter()
        .zip(outcomes.iter())
        .map(|((id, _text), outcome)| VectorRecord {
            subject_id: *id,
            kind: SubstrateKind::Entity,
            namespace: ns_str.clone(),
            field: "knowledge.atom".to_string(),
            embedding_model: Some(model_name.to_string()),
            vectors: vec![outcome.vector.clone()],
            text_fingerprint: outcome.prepared_text_fingerprint.clone(),
            updated_at: chrono::Utc::now(),
        })
        .collect();

    match vectors.insert_batch(records).await {
        Ok(summary) => {
            if summary.failed > 0 {
                tracing::warn!(
                    failed = summary.failed,
                    error = %summary.first_error,
                    "knowledge vector batch insert had failures"
                );
            }
            ModelIndexOutcome {
                affected: summary.affected,
                failed: summary.failed,
                truncation,
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "knowledge vector store unavailable");
            ModelIndexOutcome {
                affected: 0,
                failed: staged.len() as u64,
                truncation,
            }
        }
    }
}
