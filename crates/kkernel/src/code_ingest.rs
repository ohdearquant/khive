//! `kkernel code-ingest`: admin path that ingests a validated
//! `findings.json` sweep into the graph via
//! `khive_pack_code::ingest::ingest_findings_json` (ADR-085 Amendment 3).
//!
//! Findings ingestion is deliberately not a verb (ADR-085 D1, Amendment 3
//! C2): this CLI is the only writer of `finding` notes, and agents never
//! hold a bulk-ingest verb (the runner-writes rule). Validation is whole-document and fail-closed: a
//! malformed `findings.json` is rejected before any record is written.
//! `--dry-run` runs the same validation and existence checks but performs
//! no writes.

#[cfg(feature = "pack-code")]
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
#[cfg(feature = "pack-code")]
use chrono::Utc;
#[cfg(feature = "pack-code")]
use clap::Parser;
#[cfg(feature = "pack-code")]
use serde::Serialize;
#[cfg(feature = "pack-code")]
use serde_json::json;

use khive_db::StorageBackend;
#[cfg(feature = "pack-code")]
use khive_mcp::serve::{resolve_runtime_config, RuntimeConfigInputs};
#[cfg(feature = "pack-code")]
use khive_pack_code::{ingest_findings_json, CodeIngestBatch, CodeIngestOptions};
#[cfg(feature = "pack-code")]
use khive_runtime::{
    entity_fts_document, note_fts_document, secret_gate, EntityCandidateAdmission,
    EntityCandidateContext, EntityCandidateMutation, EntityCandidateOrigin,
    EntityCandidatePrepared, GateRef, IngestAuditStore, InterceptedDispatchResult, KhiveRuntime,
    Namespace, NamespaceToken, PackRegistry, RuntimeError, VerbRegistry,
};
#[cfg(feature = "pack-code")]
use khive_storage::{Entity, Note, NoteStore, SubstrateKind};

/// Upper bound on how long the real ingest path waits for the pool's writer
/// task to exit after the last write returned. Generous relative to any
/// realistic queue depth for a findings batch; hitting it means something is
/// holding a `WriterTaskHandle` clone alive (the queue never closed) or the
/// writer is wedged, and the caller is told loudly rather than returning
/// with the database file still in motion.
#[cfg(feature = "pack-code")]
const WRITER_DRAIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Synthetic gate verb for the admin-only findings batch. It is deliberately
/// distinct from the public `code.ingest` source-map verb because the two
/// operations have different arguments and storage consequences.
#[cfg(feature = "pack-code")]
const CODE_FINDINGS_INGEST_GATE_VERB: &str = "code.findings_ingest";

/// Arguments for `kkernel code-ingest`.
#[cfg(feature = "pack-code")]
#[derive(Parser, Debug)]
pub struct CodeIngestArgs {
    /// Path to a validated `findings.json` sweep.
    pub findings: PathBuf,

    /// Stable sweep identity. Falls back to `audit.date:audit.commit` from
    /// the findings document when absent.
    #[arg(long = "source-run")]
    pub source_run: Option<String>,

    /// Database path (defaults to `~/.khive/khive.db`).
    #[arg(long, env = "KHIVE_DB")]
    pub db: Option<String>,

    /// Namespace to write into.
    #[arg(long, default_value = "local")]
    pub namespace: String,

    /// Validate the document and report what would happen without writing.
    #[arg(long)]
    pub dry_run: bool,

    /// Print human-readable output instead of JSON.
    #[arg(long)]
    pub human: bool,
}

/// Outcome of one `code-ingest` pass.
#[cfg(feature = "pack-code")]
#[derive(Debug, Default, Serialize)]
pub struct CodeIngestReport {
    pub dry_run: bool,
    pub entities_created: u64,
    pub entities_skipped_existing: u64,
    pub notes_created: u64,
    pub notes_skipped_existing: u64,
    pub edges_created: u64,
    pub edges_skipped_existing: u64,
    /// Actual embedding-input truncation grouped by the model that received
    /// each bounded document. Empty for dry runs and no-embedder runs.
    pub truncation_by_model: BTreeMap<String, khive_runtime::retrieval::EmbeddingTruncationReport>,
}

/// Run one `kkernel code-ingest` pass: resolve config, validate the
/// `findings.json` document as a whole (fail-closed, before any write), then
/// persist the deterministic entity/note/edge batch record-by-record.
/// Records whose content-derived ID has ever existed, including soft-deleted
/// tombstones, are reported as skipped and never overwritten or reactivated:
/// a `finding` note's lifecycle state (`kind_status`) and deletion state are
/// curated data, not something re-ingesting the same sweep should reset.
#[cfg(feature = "pack-code")]
pub async fn run_code_ingest(args: CodeIngestArgs) -> Result<()> {
    let human = args.human;
    let report = code_ingest_batch(args).await?;

    if human {
        println!(
            "entities: {} created, {} skipped\nnotes: {} created, {} skipped\nedges: {} created, {} skipped{}",
            report.entities_created,
            report.entities_skipped_existing,
            report.notes_created,
            report.notes_skipped_existing,
            report.edges_created,
            report.edges_skipped_existing,
            if report.dry_run {
                "\n(dry run: nothing written)"
            } else {
                ""
            },
        );
        if report
            .truncation_by_model
            .values()
            .any(khive_runtime::retrieval::EmbeddingTruncationReport::any_truncated)
        {
            println!(
                "embedding truncation: {}",
                serde_json::to_string(&report.truncation_by_model)?
            );
        }
    } else {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    Ok(())
}

/// Core of `run_code_ingest`, split out so tests can assert on the returned
/// [`CodeIngestReport`] directly instead of parsing stdout.
///
/// Order matters here: the document is read, parsed, and fully validated
/// (`ingest_findings_json`), then secret-gate-preflighted, entirely BEFORE
/// any `KhiveRuntime`/database construction. This is what makes `--dry-run`
/// (and a rejected invalid document) leave the filesystem untouched: no
/// runtime, no migrations, no embedding-model registration happen until
/// after validation has already succeeded and a real (non-dry-run) write is
/// about to occur.
#[cfg(feature = "pack-code")]
async fn code_ingest_batch(args: CodeIngestArgs) -> Result<CodeIngestReport> {
    code_ingest_batch_with_runtime_setup(args, |_| Ok(())).await
}

#[cfg(feature = "pack-code")]
async fn code_ingest_batch_with_runtime_setup<F>(
    args: CodeIngestArgs,
    runtime_setup: F,
) -> Result<CodeIngestReport>
where
    F: FnOnce(&KhiveRuntime) -> Result<()>,
{
    code_ingest_batch_with_config_and_runtime_setup(args, None, runtime_setup).await
}

#[cfg(feature = "pack-code")]
fn build_code_ingest_registry(runtime: &KhiveRuntime) -> Result<VerbRegistry> {
    // Shared with `kkernel git-ingest` (`git_ingest.rs`); `Attach` requests
    // the same event-store attachment `KhiveMcpServer::with_packs` gives its
    // own registry, so a gate consultation on this path persists an audit
    // event (ADR-018 Amendment 4) exactly like a live MCP server would.
    PackRegistry::build_ingest_registry(runtime, IngestAuditStore::Attach)
        .map_err(|e| anyhow::anyhow!("{e}"))
}

#[cfg(feature = "pack-code")]
async fn code_ingest_batch_with_config_and_runtime_setup<F>(
    args: CodeIngestArgs,
    config: Option<&Path>,
    runtime_setup: F,
) -> Result<CodeIngestReport>
where
    F: FnOnce(&KhiveRuntime) -> Result<()>,
{
    code_ingest_batch_with_config_runtime_setup_and_gate(args, config, None, runtime_setup).await
}

#[cfg(feature = "pack-code")]
async fn code_ingest_batch_with_config_runtime_setup_and_gate<F>(
    args: CodeIngestArgs,
    config: Option<&Path>,
    gate_override: Option<GateRef>,
    runtime_setup: F,
) -> Result<CodeIngestReport>
where
    F: FnOnce(&KhiveRuntime) -> Result<()>,
{
    code_ingest_batch_with_provider_setup(args, config, gate_override, |_| Ok(()), runtime_setup)
        .await
}

// Host providers must be installed before registry finalization. The separate
// runtime_setup callback remains inside the allowed gate's direct-write section.
#[cfg(feature = "pack-code")]
async fn code_ingest_batch_with_provider_setup<P, F>(
    args: CodeIngestArgs,
    config: Option<&Path>,
    gate_override: Option<GateRef>,
    provider_setup: P,
    runtime_setup: F,
) -> Result<CodeIngestReport>
where
    P: FnOnce(&KhiveRuntime) -> Result<()>,
    F: FnOnce(&KhiveRuntime) -> Result<()>,
{
    let bytes = std::fs::read(&args.findings)
        .with_context(|| format!("failed to read {}", args.findings.display()))?;

    let ns = Namespace::parse(&args.namespace).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut cfg = resolve_runtime_config(RuntimeConfigInputs {
        db: args.db.as_deref(),
        config,
        namespace: ns,
        namespace_explicit: true,
        actor_explicit: false,
        no_embed: false,
        packs: None,
        brain_profile: None,
    })?;
    if let Some(gate) = gate_override {
        cfg.gate = gate;
    }

    // The write path below persists `finding` notes directly through
    // EntityStore/NoteStore/GraphStore rather than through pack dispatch (see
    // `preflight_secret_gate` below), so it must independently confirm the
    // `code` pack is actually part of this run's configured pack set —
    // otherwise a misconfigured `KHIVE_PACKS`/`--pack` could accept
    // `finding` records into a graph that never declared the kind.
    if !cfg.packs.iter().any(|p| p == "code") {
        anyhow::bail!(
            "the `code` pack is not in the configured pack set {:?}; `finding` notes require it \
             to be loaded (set KHIVE_PACKS to include `code`, or drop --pack overrides)",
            cfg.packs
        );
    }

    // Whole-document validation before any runtime/database construction
    // (fail-closed): a malformed findings.json returns Err here and the
    // process exits nonzero with zero filesystem effect.
    let batch = ingest_findings_json(
        &bytes,
        CodeIngestOptions {
            namespace: cfg.default_namespace.as_str(),
            observed_at: Utc::now(),
            source_run: args.source_run.as_deref(),
        },
    )
    .with_context(|| format!("{} failed validation", args.findings.display()))?;

    // Prepare entity admission before opening a database, retaining each
    // candidate's immutable manifest snapshot through its eventual write.
    // Notes retain their ordinary blocking scanner on this direct path.
    let entity_candidates = preflight_secret_gate(&batch)?;

    if args.dry_run {
        return dry_run_report(cfg.db_path.as_deref(), &batch).await;
    }

    let runtime = KhiveRuntime::new(cfg).map_err(|e| anyhow::anyhow!("{e}"))?;
    provider_setup(&runtime)?;
    let registry = build_code_ingest_registry(&runtime)?;
    let gate_args = json!({
        "input_kind": "findings_json",
        "record_counts": {
            "entities": batch.entities.len(),
            "notes": batch.notes.len(),
            "edges": batch.edges.len(),
        }
    });
    // Every path out of the write section below — success or error — must
    // still drain the pool's writer task before this function returns, so
    // the section runs as an inner block and the drain happens once, after
    // it, on the captured result.
    let gated_result = registry
        .dispatch_intercepted_with_metadata_with_identity(
            CODE_FINDINGS_INGEST_GATE_VERB,
            &gate_args,
            None,
            |resolved_ns| async {
                let direct_result: Result<CodeIngestReport> = async {
                    runtime_setup(&runtime)?;
                    let token = runtime
                        .authorize(resolved_ns)
                        .map_err(|e| anyhow::anyhow!("{e}"))
                        .context("failed to authorize namespace")?;

                    // One immutable model-name snapshot governs this ingest pass. Each report
                    // below is still derived from the corresponding completed embed call, so a
                    // provider cannot appear in execution without also appearing in reporting.
                    let embedding_model_names = runtime.registered_embedding_model_names();

                    let mut report = CodeIngestReport {
                        dry_run: false,
                        ..CodeIngestReport::default()
                    };

        let entities = runtime
            .entities(&token)
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        for (entity, prepared) in batch.entities.iter().zip(entity_candidates) {
            let existing = entities
                .get_entity_including_deleted(entity.id)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if existing.is_some() {
                report.entities_skipped_existing += 1;
                continue;
            }
            let finalized = match persist_ingest_entity(&runtime, &token, prepared).await? {
                EntityCandidateAdmission::Conflict => {
                    report.entities_skipped_existing += 1;
                    continue;
                }
                EntityCandidateAdmission::Committed(_) => true,
                EntityCandidateAdmission::Legacy(_) => false,
            };
            report.entities_created += 1;

            let doc = entity_fts_document(entity);
            let embed_body = doc.body.clone();
            if !finalized {
                if let Ok(fts) = runtime.text(&token) {
                    if let Err(e) = fts.upsert_document(doc).await {
                        tracing::warn!(
                            entity_id = %entity.id,
                            error = %e,
                            "code-ingest: entity FTS indexing failed (non-fatal)"
                        );
                    }
                }
            }
            for model_name in &embedding_model_names {
                match runtime
                    .embed_document_with_model_outcome(model_name, &embed_body)
                    .await
                {
                    Ok(outcome) => {
                        report
                            .truncation_by_model
                            .entry(model_name.clone())
                            .or_default()
                            .observe(&outcome);
                        if let Ok(vs) = runtime.vectors_for_model(&token, model_name) {
                            if let Err(e) = vs
                                .insert(
                                    entity.id,
                                    SubstrateKind::Entity,
                                    token.namespace().as_str(),
                                    // Canonical field label for the entity body
                                    // vector (khive-runtime/src/operations.rs,
                                    // curation.rs) — must match so vector
                                    // provenance metadata agrees with every
                                    // other write path.
                                    "entity.body",
                                    vec![outcome.vector],
                                )
                                .await
                            {
                                tracing::warn!(
                                    entity_id = %entity.id,
                                    model = %model_name,
                                    error = %e,
                                    "code-ingest: entity vector insert failed (non-fatal)"
                                );
                            }
                        }
                    }
                    Err(e) => tracing::warn!(
                        entity_id = %entity.id,
                        model = %model_name,
                        error = %e,
                        "code-ingest: entity embedding failed (non-fatal)"
                    ),
                }
            }
        }

        let notes = runtime.notes_async(&token).await.map_err(|e| anyhow::anyhow!("{e}"))?;
        for note in &batch.notes {
            let existing = notes
                .get_note_including_deleted(note.id)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if existing.is_some() {
                report.notes_skipped_existing += 1;
                continue;
            }
            report.notes_created += 1;
            persist_ingest_note(notes.as_ref(), note).await?;

            if let Ok(fts) = runtime.text_for_notes(&token) {
                if let Err(e) = fts.upsert_document(note_fts_document(note)).await {
                    tracing::warn!(
                        note_id = %note.id,
                        error = %e,
                        "code-ingest: note FTS indexing failed (non-fatal)"
                    );
                }
            }
            for model_name in &embedding_model_names {
                match runtime
                    .embed_document_with_model_outcome(model_name, &note.content)
                    .await
                {
                    Ok(outcome) => {
                        report
                            .truncation_by_model
                            .entry(model_name.clone())
                            .or_default()
                            .observe(&outcome);
                        if let Ok(vs) = runtime.vectors_for_model(&token, model_name) {
                            if let Err(e) = vs
                                .insert(
                                    note.id,
                                    SubstrateKind::Note,
                                    token.namespace().as_str(),
                                    "note.content",
                                    vec![outcome.vector],
                                )
                                .await
                            {
                                tracing::warn!(
                                    note_id = %note.id,
                                    model = %model_name,
                                    error = %e,
                                    "code-ingest: note vector insert failed (non-fatal)"
                                );
                            }
                        }
                    }
                    Err(e) => tracing::warn!(
                        note_id = %note.id,
                        model = %model_name,
                        error = %e,
                        "code-ingest: note embedding failed (non-fatal)"
                    ),
                }
            }
        }

        let graph = runtime.graph(&token).map_err(|e| anyhow::anyhow!("{e}"))?;
        for edge in &batch.edges {
            let existing = graph
                .get_edge_including_deleted(edge.id)
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
            if existing.is_some() {
                report.edges_skipped_existing += 1;
                continue;
            }
            report.edges_created += 1;
            graph
                .upsert_edge(edge.clone())
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))?;
        }

                    Ok(report)
                }
                .await;

                direct_result
                    .map(|report| {
                        let audit_result = json!({
                            "entities_created": report.entities_created,
                            "entities_skipped_existing": report.entities_skipped_existing,
                            "notes_created": report.notes_created,
                            "notes_skipped_existing": report.notes_skipped_existing,
                            "edges_created": report.edges_created,
                            "edges_skipped_existing": report.edges_skipped_existing,
                        });
                        InterceptedDispatchResult::new(audit_result, report)
                    })
                    .map_err(|err| RuntimeError::Internal(err.to_string()))
            },
        )
        .await;
    let ingest_result = gated_result
        .map(|outcome| outcome.metadata)
        .map_err(|err| anyhow::anyhow!("{err}"));

    // The migrated stores above route writes through the pool's shared
    // writer task (ADR-067 Component A), which owns its own SQLite
    // connection and exits only after every WriterTaskHandle clone has
    // dropped and the queue has drained. That connection's close fires
    // SQLite's close-time WAL checkpoint, so until the task exits the
    // database file bytes can still move after this function returns. The
    // inner block above dropped every store handle and the token on its way
    // out (success or error); dropping the runtime here closes the queue.
    // Then await the task's exit with a bounded, loud timeout — on BOTH
    // paths, so an early error return cannot leave the file still moving.
    drop(registry);
    let writer_join = take_writer_task_join_or_warn(runtime.backend().pool());
    drop(runtime);

    settle_writer_drain(ingest_result, writer_join, WRITER_DRAIN_TIMEOUT).await
}

// The runtime consumes the same prepared candidate that passed the pre-database
// check. Only its unchanged legacy decision reaches the ordinary store writer.
#[cfg(feature = "pack-code")]
async fn persist_ingest_entity(
    runtime: &KhiveRuntime,
    token: &NamespaceToken,
    prepared: EntityCandidatePrepared,
) -> Result<EntityCandidateAdmission> {
    let admission = runtime
        .try_commit_manifest_entity_candidate(
            token,
            prepared,
            EntityCandidateMutation::CreateIfAbsent,
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    if let EntityCandidateAdmission::Legacy(entity) = &admission {
        runtime
            .entities(token)
            .map_err(|error| anyhow::anyhow!("{error}"))?
            .upsert_entity(entity.clone())
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))?;
    }
    Ok(admission)
}

#[cfg(feature = "pack-code")]
async fn persist_ingest_note(store: &dyn NoteStore, note: &Note) -> Result<()> {
    secret_gate::reject_reserved_secret_gate_property(note.properties.as_ref())
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    store
        .upsert_note(note.clone())
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
}

/// Take the pool's writer-task JoinHandle for the drain, warning loudly when
/// a previously stored handle is unavailable at take time.
///
/// A missing handle is benign when no writer-task handle was ever stored: no
/// queue-routed write occurred, or writer-task setup degraded before a handle
/// could be stored. It is a drain-ownership problem only when a handle was
/// stored and another caller already consumed the one-shot slot.
#[cfg(feature = "pack-code")]
fn take_writer_task_join_or_warn(
    pool: &khive_db::ConnectionPool,
) -> Option<tokio::task::JoinHandle<()>> {
    let writer_join = pool.take_writer_task_join();
    if writer_join.is_none() && pool.write_queue_active() && pool.writer_task_join_was_stored() {
        tracing::warn!(
            "writer-task JoinHandle was stored but is absent at drain time; \
             another caller may have taken the one-shot drain handle, so \
             'return implies settled' is not enforced by this call"
        );
    }
    writer_join
}

/// Await the taken writer-task JoinHandle and reconcile the drain outcome
/// with the ingest outcome — the "return implies settled" contract's
/// enforcement point (extracted from `code_ingest_batch_with_runtime_setup`
/// so each outcome arm is unit-testable with a synthetic handle).
///
/// `timeout` bounds the drain wait (production passes [`WRITER_DRAIN_TIMEOUT`]).
/// Returns the ingest result unchanged on a clean drain, and — when the
/// ingest itself failed — also unchanged on a drain problem (the ingest error
/// is primary; a drain problem is logged, never masks it). Bails when the
/// ingest succeeded but the drain did not settle.
#[cfg(feature = "pack-code")]
async fn settle_writer_drain(
    ingest_result: Result<CodeIngestReport>,
    writer_join: Option<tokio::task::JoinHandle<()>>,
    timeout: std::time::Duration,
) -> Result<CodeIngestReport> {
    if let Some(join) = writer_join {
        let drained = tokio::time::timeout(timeout, join).await;
        match (&ingest_result, drained) {
            (_, Ok(Ok(()))) => {}
            // The ingest itself failed: that error is the primary one. A
            // drain problem on this path is logged, not returned, so it
            // cannot mask the actual failure.
            (Err(_), Ok(Err(join_err))) => {
                tracing::warn!(error = %join_err, "writer task terminated abnormally after failed ingest");
            }
            (Err(_), Err(_elapsed)) => {
                tracing::warn!(
                    timeout = ?timeout,
                    "writer task did not drain after failed ingest; database file state may still be unsettled"
                );
            }
            (Ok(_), Ok(Err(join_err))) => anyhow::bail!(
                "writer task terminated abnormally after ingest completed: {join_err}"
            ),
            // Pinned behavior (fail-loud is the deliberate choice): the ingest
            // reported success, so some or all of its writes may already be in
            // the file; we bail anyway because "return implies settled" cannot
            // be proven until the writer task has exited. The JoinHandle is
            // consumed by `timeout()` above, so the task DETACHES and keeps
            // running after this bail — its close-time WAL checkpoint may
            // still move the database bytes after this function returns.
            (Ok(_), Err(_elapsed)) => anyhow::bail!(
                "writer task did not drain within {timeout:?} after ingest; \
                 database file state may still be unsettled"
            ),
        }
    }
    ingest_result
}

/// Scan a final entity before database construction and retain its snapshot.
#[cfg(feature = "pack-code")]
fn prepare_ingest_entity(entity: &Entity, record: &str) -> Result<EntityCandidatePrepared> {
    let context =
        EntityCandidateContext::new(&entity.namespace, EntityCandidateOrigin::CodeFindingsIngest);
    secret_gate::locate(context.check_name_description(&entity.name), record, "name")
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    if let Some(description) = &entity.description {
        secret_gate::locate(
            context.check_name_description(description),
            record,
            "description",
        )
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    }
    secret_gate::locate(
        context.check_properties(entity.properties.as_ref()),
        record,
        "properties",
    )
    .map_err(|error| anyhow::anyhow!("{error}"))?;
    secret_gate::locate(context.check_tags(&entity.tags), record, "tags")
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    context
        .prepare(entity.clone())
        .map_err(|error| anyhow::anyhow!("{error}"))
}

/// Validate the complete batch before any storage construction or write.
#[cfg(feature = "pack-code")]
fn preflight_secret_gate(batch: &CodeIngestBatch) -> Result<Vec<EntityCandidatePrepared>> {
    let mut prepared = Vec::with_capacity(batch.entities.len());
    for (index, entity) in batch.entities.iter().enumerate() {
        prepared.push(prepare_ingest_entity(entity, &format!("entity[{index}]"))?);
    }
    for (index, note) in batch.notes.iter().enumerate() {
        let record = format!("note[{index}]");
        secret_gate::check_note_fields_at(
            &note.content,
            note.name.as_deref(),
            note.properties.as_ref(),
            &record,
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        secret_gate::reject_reserved_secret_gate_property(note.properties.as_ref())
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    Ok(prepared)
}

/// Report what `code_ingest_batch` would create/skip without writing
/// anything.
///
/// When `db_path` is absent, or points at a path that does not yet exist on
/// disk, every record is reported as would-create and nothing is touched —
/// there is no existing state to check identity against, so opening (and
/// thereby creating) a database purely to answer "does this id exist" would
/// itself be the mutation the dry-run contract forbids.
///
/// When the path exists, existence (including soft-deleted rows, because a
/// deterministic ID is never reusable) is checked against a snapshot copy
/// of it: `StorageBackend::sqlite_read_only`'s `SQLITE_OPEN_READ_ONLY` plus
/// `PRAGMA query_only = ON` blocks logical writes, but SQLite still performs
/// ordinary WAL shared-memory maintenance on open, which creates or updates
/// the `-shm` sidecar next to whatever path it is pointed at. Opening the
/// target path directly would therefore still touch it. Instead, the
/// database file (and its `-wal`/`-shm` sidecars, if present — an existing
/// WAL file holds uncheckpointed rows that a plain copy of the main db file
/// alone would miss, and the read-only open requires the shared-memory
/// index beside a non-empty WAL) are copied into a scratch temp directory
/// and marked read-only, and the checks run against that frozen copy. No
/// migrations run and no embedding models are registered, unlike
/// `KhiveRuntime::new`.
#[cfg(feature = "pack-code")]
async fn dry_run_report(
    db_path: Option<&Path>,
    batch: &CodeIngestBatch,
) -> Result<CodeIngestReport> {
    let mut report = CodeIngestReport {
        dry_run: true,
        ..CodeIngestReport::default()
    };

    let existing_path = db_path.filter(|p| p.exists());
    let Some(db_path) = existing_path else {
        report.entities_created = batch.entities.len() as u64;
        report.notes_created = batch.notes.len() as u64;
        report.edges_created = batch.edges.len() as u64;
        return Ok(report);
    };

    let (backend, _snapshot_dir) = open_read_only_snapshot(db_path)?;
    // A UUID collision includes tombstones and rows stamped in another namespace.
    // Typed reads also refuse malformed stored records instead of hiding decode errors.
    let entities = backend.entities().map_err(|e| anyhow::anyhow!("{e}"))?;
    for entity in &batch.entities {
        let existing = entities
            .get_entity_including_deleted(entity.id)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        if existing.is_some() {
            report.entities_skipped_existing += 1;
        } else {
            report.entities_created += 1;
        }
    }
    let notes = backend
        .notes_async()
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    for note in &batch.notes {
        let existing = notes
            .get_note_including_deleted(note.id)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        if existing.is_some() {
            report.notes_skipped_existing += 1;
        } else {
            report.notes_created += 1;
        }
    }
    let graph = backend.graph().map_err(|e| anyhow::anyhow!("{e}"))?;
    for edge in &batch.edges {
        let existing = graph
            .get_edge_including_deleted(edge.id)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        if existing.is_some() {
            report.edges_skipped_existing += 1;
        } else {
            report.edges_created += 1;
        }
    }

    Ok(report)
}

/// Copy `db_path` (and its `-wal` sidecar, if present) into a fresh scratch
/// temp directory and open the copy read-only. The caller must keep the
/// returned `TempDir` alive for as long as the backend is used; dropping it
/// deletes the snapshot. Any `-shm` maintenance the read-only open performs
/// lands on this disposable copy, never on `db_path`'s own sidecar.
pub(crate) fn open_read_only_snapshot(
    db_path: &Path,
) -> Result<(StorageBackend, tempfile::TempDir)> {
    let mut config = khive_runtime::RuntimeConfig {
        db_path: Some(db_path.to_path_buf()),
        ..khive_runtime::RuntimeConfig::no_embeddings()
    };
    let wal_ceiling = config.resolve_wal_ceiling_policy(true)?;
    let snapshot_dir = tempfile::TempDir::new()
        .context("failed to create a scratch directory for the dry-run db snapshot")?;
    let file_name = db_path
        .file_name()
        .with_context(|| format!("{} has no file name component", db_path.display()))?;
    let snapshot_db = snapshot_dir.path().join(file_name);
    std::fs::copy(db_path, &snapshot_db)
        .with_context(|| format!("failed to snapshot {} for dry-run", db_path.display()))?;

    let wal_path = wal_sidecar_path(db_path);
    if wal_path.exists() {
        let snapshot_wal = wal_sidecar_path(&snapshot_db);
        std::fs::copy(&wal_path, &snapshot_wal)
            .with_context(|| format!("failed to snapshot {} for dry-run", wal_path.display()))?;
    }
    // The read-only open below refuses a non-empty WAL sidecar with no
    // shared-memory index beside it (immutable mode would drop committed
    // frames) and refuses a writable one (a live index is not a snapshot).
    // Carry the `-shm` beside the WAL copy and mark both copies read-only:
    // this private point-in-time copy is exactly the frozen snapshot form
    // that open accepts. `fs::copy` preserves the source's (writable)
    // permission bits, so the freeze is required, not decorative.
    let shm_path = shm_sidecar_path(db_path);
    if shm_path.exists() {
        let snapshot_shm = shm_sidecar_path(&snapshot_db);
        std::fs::copy(&shm_path, &snapshot_shm)
            .with_context(|| format!("failed to snapshot {} for dry-run", shm_path.display()))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for sidecar in [
            wal_sidecar_path(&snapshot_db),
            shm_sidecar_path(&snapshot_db),
        ] {
            if sidecar.exists() {
                let mut permissions = std::fs::metadata(&sidecar)
                    .with_context(|| format!("stat snapshot sidecar {}", sidecar.display()))?
                    .permissions();
                permissions.set_mode(0o444);
                std::fs::set_permissions(&sidecar, permissions)
                    .with_context(|| format!("freeze snapshot sidecar {}", sidecar.display()))?;
            }
        }
    }

    let backend = StorageBackend::sqlite_read_only_with_max_readers_and_wal_ceiling(
        &snapshot_db,
        None,
        wal_ceiling,
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok((backend, snapshot_dir))
}

/// The `-wal` sidecar path SQLite uses alongside a WAL-mode database file.
fn wal_sidecar_path(db_path: &Path) -> PathBuf {
    let mut name = db_path.as_os_str().to_owned();
    name.push("-wal");
    PathBuf::from(name)
}

/// The `-shm` shared-memory index path SQLite uses alongside a WAL-mode
/// database file.
fn shm_sidecar_path(db_path: &Path) -> PathBuf {
    let mut name = db_path.as_os_str().to_owned();
    name.push("-shm");
    PathBuf::from(name)
}

#[cfg(all(test, feature = "pack-code"))]
#[path = "code_ingest/entity_admission_tests.rs"]
mod entity_admission_tests;

#[cfg(all(test, feature = "pack-code"))]
#[path = "code_ingest/note_fields_tests.rs"]
mod note_fields_tests;

#[cfg(all(test, feature = "pack-code"))]
#[path = "code_ingest/dry_run_collision_tests.rs"]
mod dry_run_collision_tests;

#[cfg(all(test, feature = "pack-code"))]
#[path = "code_ingest/tests.rs"]
mod tests;
