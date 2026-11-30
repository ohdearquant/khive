//! ProposalApplyWorker implementation.

use uuid::Uuid;

use khive_runtime::{
    atomic_prepare::{
        apply_post_commit_effects_with_report, prepare_add_entity, prepare_add_note, prepare_op,
        prepare_update_entity_plan,
    },
    curation::{ContentMergeStrategy, EntityDedupMergePolicy, EntityPatch},
    retrieval::EmbeddingTruncationReport,
    AtomicOpPlan, AtomicRunOutcome, CanonicalApplyError, EdgeListFilter, KhiveRuntime,
    NamespaceToken, RuntimeError, VerbRegistry,
};
use khive_storage::types::PageRequest;
use khive_storage::{EdgeRelation, EventFilter};
use khive_types::pack::pack_registry_tag;
use khive_types::{
    ApplyResult, EventKind, Id128, ProposalAppliedPayload, ProposalChangeset,
    ProposalCreatedPayload, Timestamp,
};

use super::budget::{
    check_note_proposal_admission, count_new_entries, has_multi_step_compound, WriteBudget,
};
use crate::projection_worker::ProposalsProjectionWorker;

/// Proposal apply bypasses the generic create/update/merge handlers. Enforce
/// their registry-row boundary before building a write plan or calling merge.
fn refuse_registry_tags(tags: &[String], verb: &str) -> Result<(), RuntimeError> {
    let Some(tag) = tags
        .iter()
        .find_map(|candidate| pack_registry_tag(candidate))
    else {
        return Ok(());
    };
    Err(RuntimeError::InvalidInput(format!(
        "{verb} refuses registry tag {tag:?}: registry rows are written only by the owning pack"
    )))
}

pub(super) enum PreparedApply {
    Atomic {
        plans: Vec<AtomicOpPlan>,
        created_records: Vec<PendingCreatedRecord>,
    },
    CanonicalMerge {
        into_id: Uuid,
        from_id: Uuid,
    },
}

pub(super) enum PendingCreatedRecord {
    Id(Uuid),
    Edge {
        source_id: Uuid,
        target_id: Uuid,
        relation: EdgeRelation,
    },
}

#[derive(Clone, Copy, Debug)]
enum ReconciliationStage {
    PostCommitReindex,
    CreatedRecordResolution,
}

impl ReconciliationStage {
    fn as_str(self) -> &'static str {
        match self {
            Self::PostCommitReindex => "post_commit_reindex",
            Self::CreatedRecordResolution => "created_record_resolution",
        }
    }
}

enum ApplyChangesetOutcome {
    OutcomeUnknown {
        error: RuntimeError,
    },
    Applied {
        created_records: Vec<Uuid>,
        embedding_truncation: EmbeddingTruncationReport,
    },
    /// Base DML is durable, but the worker cannot safely publish success yet.
    /// Keeping the proposal in `applying` makes repeated worker invocations a
    /// no-op and leaves a stable operator-reconciliation state.
    CommittedNeedsReconciliation {
        stage: ReconciliationStage,
        error: RuntimeError,
        embedding_truncation: EmbeddingTruncationReport,
    },
}

/// Worker that applies approved proposal changesets.
pub struct ProposalApplyWorker {
    pub(crate) runtime: KhiveRuntime,
    pub(crate) projection: ProposalsProjectionWorker,
}

impl ProposalApplyWorker {
    /// Create a new apply worker backed by the given runtime.
    pub fn new(runtime: KhiveRuntime) -> Self {
        let projection = ProposalsProjectionWorker::new(runtime.clone());
        Self {
            runtime,
            projection,
        }
    }

    /// Validate entity identity before proposal admission or supersession preparation.
    pub(crate) async fn validate_supersede_entity_preconditions(
        &self,
        token: &NamespaceToken,
        changeset: &ProposalChangeset,
    ) -> Result<(), RuntimeError> {
        let mut pending = vec![changeset];
        while let Some(step) = pending.pop() {
            match step {
                ProposalChangeset::SupersedeEntity { old, new } => {
                    for id in [old, new] {
                        let id = Uuid::from_u128(id.to_u128());
                        match self.runtime.get_entity(token, id).await {
                            Ok(_) => {}
                            Err(RuntimeError::NotFound(detail)) => {
                                return Err(RuntimeError::NotFound(format!(
                                    "{id} does not name a live entity: {detail}"
                                )));
                            }
                            Err(error) => return Err(error),
                        }
                    }
                }
                // Stack order preserves the submitted order, including nested steps.
                ProposalChangeset::Compound { steps } => pending.extend(steps.iter().rev()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Check approval threshold; apply changeset if met. Failures known to be
    /// pre-commit emit `ProposalApplied { Failed }`; post-commit failures leave
    /// the proposal in `applying` for reconciliation and are never replayed.
    pub async fn maybe_apply(
        &self,
        token: &NamespaceToken,
        proposal_id: Uuid,
        registry: &VerbRegistry,
        max_new_entries: Option<u64>,
    ) -> Result<(), RuntimeError> {
        self.maybe_apply_with_report(token, proposal_id, registry, max_new_entries)
            .await
            .map(|_| ())
    }

    /// Truncation-reporting form of [`Self::maybe_apply`]. Returns aggregate
    /// embedding-input truncation observed by a successful apply.
    pub async fn maybe_apply_with_report(
        &self,
        token: &NamespaceToken,
        proposal_id: Uuid,
        registry: &VerbRegistry,
        max_new_entries: Option<u64>,
    ) -> Result<EmbeddingTruncationReport, RuntimeError> {
        let row = match self.projection.get_proposal_row(token, proposal_id).await? {
            Some(r) => r,
            None => return Ok(EmbeddingTruncationReport::default()),
        };

        if row.status != "approved" || row.reject_count > 0 {
            return Ok(EmbeddingTruncationReport::default());
        }

        let changeset = match self.load_changeset(token, proposal_id).await {
            Ok(cs) => cs,
            Err(e) => {
                self.emit_apply_failed(token, proposal_id, e.to_string(), 0, None)
                    .await;
                return Ok(EmbeddingTruncationReport::default());
            }
        };

        let legacy_preimage = if matches!(changeset, ProposalChangeset::Canonical { .. }) {
            None
        } else {
            Some(khive_types::event::ProposalPreimageStatus::None)
        };
        if let Err(error) = crate::canonical_apply::validate_proposal(&changeset, registry) {
            self.emit_apply_failed(token, proposal_id, error.to_string(), 0, legacy_preimage)
                .await;
            return Ok(EmbeddingTruncationReport::default());
        }
        let success_preimage = match &changeset {
            ProposalChangeset::Canonical {
                schema_version,
                delta,
            } => Some(crate::canonical_apply::preimage_status(
                &crate::canonical_apply::decode_delta(delta, Some(*schema_version))?,
            )),
            _ => legacy_preimage,
        };
        if has_multi_step_compound(&changeset) {
            self.emit_apply_failed(
                token,
                proposal_id,
                "multi-step Compound proposals are not supported until atomic proposal apply is available"
                    .to_string(),
                0,
                legacy_preimage,
            )
            .await;
            return Ok(EmbeddingTruncationReport::default());
        }

        if let Some(max) = max_new_entries {
            let needed = count_new_entries(&changeset);
            if needed > max {
                self.emit_apply_failed(
                    token,
                    proposal_id,
                    RuntimeError::WriteBudgetExceeded {
                        max_new_entries: max,
                        attempted_new_entries: max + 1,
                    }
                    .to_string(),
                    0,
                    legacy_preimage,
                )
                .await;
                return Ok(EmbeddingTruncationReport::default());
            }
        }

        let claimed = self.projection.pre_apply_cas(token, proposal_id).await?;
        if !claimed {
            tracing::debug!(
                proposal_id = %proposal_id,
                "ProposalApplyWorker: pre-apply CAS missed — proposal already in \
                 non-approved state (withdrawn or applied concurrently); skipping"
            );
            return Ok(EmbeddingTruncationReport::default());
        }

        let apply_result = self
            .apply_changeset(
                token,
                &changeset,
                registry,
                &mut WriteBudget::new(max_new_entries),
            )
            .await;

        let embedding_truncation = match apply_result {
            Ok(ApplyChangesetOutcome::Applied {
                created_records,
                embedding_truncation,
            }) => {
                let created_ids: Vec<Id128> = created_records
                    .iter()
                    .map(|id| Id128::from_u128(id.as_u128()))
                    .collect();
                self.finalize_apply_success(token, proposal_id, created_ids, success_preimage)
                    .await;
                embedding_truncation
            }
            Ok(ApplyChangesetOutcome::CommittedNeedsReconciliation {
                stage,
                error,
                embedding_truncation,
            }) => {
                tracing::error!(
                    proposal_id = %proposal_id,
                    stage = stage.as_str(),
                    error = %error,
                    committed = true,
                    retryable = false,
                    "ProposalApplyWorker: proposal changeset committed but post-commit work \
                     failed; leaving projection in 'applying' for operator reconciliation"
                );
                embedding_truncation
            }
            Ok(ApplyChangesetOutcome::OutcomeUnknown { error }) => {
                tracing::error!(
                    proposal_id = %proposal_id,
                    error = %khive_runtime::secret_gate::bounded_masked_log_text(&error.to_string()),
                    retryable = false,
                    "canonical apply outcome unknown; leaving proposal applying for reconciliation"
                );
                EmbeddingTruncationReport::default()
            }
            Err(e) => {
                self.emit_apply_failed(
                    token,
                    proposal_id,
                    e.proposal_failure_message(),
                    0,
                    legacy_preimage,
                )
                .await;
                if let Err(e2) = self
                    .projection
                    .revert_applying_to_approved(token, proposal_id)
                    .await
                {
                    tracing::warn!(
                        proposal_id = %proposal_id,
                        error = %e2,
                        "ProposalApplyWorker: failed to revert 'applying' back to 'approved' \
                         after failed apply — proposal may be stuck in 'applying'"
                    );
                }
                EmbeddingTruncationReport::default()
            }
        };

        Ok(embedding_truncation)
    }

    /// Load the ProposalCreated event payload to get the changeset.
    pub(crate) async fn load_changeset(
        &self,
        token: &NamespaceToken,
        proposal_id: Uuid,
    ) -> Result<ProposalChangeset, RuntimeError> {
        let event_store = self.runtime.events(token)?;
        let filter = EventFilter {
            kinds: vec![EventKind::ProposalCreated],
            payload_proposal_id: Some(proposal_id),
            ..Default::default()
        };
        let page = event_store
            .query_events(
                filter,
                PageRequest {
                    offset: 0,
                    limit: 1,
                },
            )
            .await
            .map_err(RuntimeError::Storage)?;

        let event = page.items.into_iter().next().ok_or_else(|| {
            RuntimeError::NotFound(format!(
                "ProposalCreated event not found for proposal_id {proposal_id}"
            ))
        })?;

        let payload_str = event.payload.to_string();
        let payload: ProposalCreatedPayload = serde_json::from_str(&payload_str).map_err(|e| {
            RuntimeError::Internal(format!(
                "failed to deserialize ProposalCreated payload: {e}"
            ))
        })?;

        Ok(payload.changeset)
    }

    /// Apply one prepared changeset. `Err` is reserved for failures before a
    /// durable atomic outcome is observed. Once the atomic runner reports
    /// `Committed`, every later failure is returned as
    /// `CommittedNeedsReconciliation` so the caller cannot emit Failed/revert.
    async fn apply_changeset(
        &self,
        token: &NamespaceToken,
        changeset: &ProposalChangeset,
        registry: &VerbRegistry,
        budget: &mut WriteBudget,
    ) -> Result<ApplyChangesetOutcome, CanonicalApplyError> {
        // ADR-021 Delta 4 clears declared ownership before preparing any
        // approved proposal, including a legacy changeset.
        let applying_token = token.without_declared_ownership();
        if let ProposalChangeset::Canonical {
            schema_version,
            delta,
        } = changeset
        {
            let decoded = crate::canonical_apply::decode_delta(delta, Some(*schema_version))?;
            for op in &decoded.ops {
                if matches!(op, khive_changeset::Op::Create(_)) {
                    budget.consume_new_entry()?;
                }
            }
            // A direct `apply_changeset` call is gated by registry dispatch; a reviewed
            // proposal reaches the landing path here instead, so its wrapper is checked
            // against the applying caller before anything is prepared.
            registry.authorize_canonical_changeset(token, delta).await?;
            return match crate::canonical_apply::apply_delta(
                &self.runtime,
                registry,
                &applying_token,
                delta,
                Some(*schema_version),
            )
            .await?
            {
                crate::canonical_apply::CanonicalApplyOutcome::Committed {
                    created_records,
                    embedding_truncation,
                    reconciliation,
                } => match reconciliation {
                    None => Ok(ApplyChangesetOutcome::Applied {
                        created_records,
                        embedding_truncation,
                    }),
                    Some(error) => Ok(ApplyChangesetOutcome::CommittedNeedsReconciliation {
                        stage: ReconciliationStage::PostCommitReindex,
                        error,
                        embedding_truncation,
                    }),
                },
                crate::canonical_apply::CanonicalApplyOutcome::RolledBack { error } => {
                    Err(error.into())
                }
                crate::canonical_apply::CanonicalApplyOutcome::OutcomeUnknown { error } => {
                    Ok(ApplyChangesetOutcome::OutcomeUnknown { error })
                }
            };
        }
        match self
            .prepare_changeset(&applying_token, changeset, registry, budget)
            .await?
        {
            PreparedApply::Atomic {
                plans,
                created_records,
            } => {
                let outcome = khive_runtime::run_atomic_unit(self.runtime.sql().as_ref(), plans)
                    .await
                    .map_err(|error| RuntimeError::Storage(error.0))?;
                match outcome {
                    AtomicRunOutcome::Committed { post_commit } => {
                        let outcomes = match apply_post_commit_effects_with_report(
                            &self.runtime,
                            token,
                            post_commit,
                        )
                        .await
                        {
                            Ok(outcomes) => outcomes,
                            Err(error) => {
                                return Ok(ApplyChangesetOutcome::CommittedNeedsReconciliation {
                                    stage: ReconciliationStage::PostCommitReindex,
                                    error,
                                    embedding_truncation: EmbeddingTruncationReport::default(),
                                });
                            }
                        };
                        let mut embedding_truncation = EmbeddingTruncationReport::default();
                        for outcome in outcomes {
                            embedding_truncation.merge(outcome.truncation);
                        }
                        match self.resolve_created_records(token, created_records).await {
                            Ok(created_records) => Ok(ApplyChangesetOutcome::Applied {
                                created_records,
                                embedding_truncation,
                            }),
                            Err(error) => Ok(ApplyChangesetOutcome::CommittedNeedsReconciliation {
                                stage: ReconciliationStage::CreatedRecordResolution,
                                error,
                                embedding_truncation,
                            }),
                        }
                    }
                    AtomicRunOutcome::RolledBack {
                        failed_op_index,
                        failure,
                    } => Err(RuntimeError::Internal(format!(
                        "atomic proposal apply rolled back at plan {failed_op_index}: {failure:?}"
                    ))
                    .into()),
                }
            }
            PreparedApply::CanonicalMerge { into_id, from_id } => {
                let summary = self
                    .runtime
                    .merge_entity(
                        token,
                        into_id,
                        from_id,
                        EntityDedupMergePolicy::PreferInto,
                        ContentMergeStrategy::Append,
                        false,
                    )
                    .await?;
                Ok(ApplyChangesetOutcome::Applied {
                    created_records: vec![],
                    embedding_truncation: summary.embedding_truncation,
                })
            }
        }
    }

    pub(super) fn prepare_changeset<'a>(
        &'a self,
        token: &'a NamespaceToken,
        changeset: &'a ProposalChangeset,
        registry: &'a VerbRegistry,
        budget: &'a mut WriteBudget,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<PreparedApply, RuntimeError>> + Send + 'a>,
    > {
        Box::pin(async move {
            match changeset {
                ProposalChangeset::Canonical { .. } => Err(RuntimeError::InvalidInput(
                    "Canonical must use the shared guarded change-set landing path".into(),
                )),
                ProposalChangeset::AddEntity { entity } => {
                    let kind =
                        crate::handlers::canonical_entity_kind(entity.kind.as_str(), registry)?;
                    refuse_registry_tags(&entity.tags, "create")?;
                    budget.consume_new_entry()?;
                    if let Some(hook) = registry.find_kind_hook(&kind) {
                        let mut draft = entity.clone();
                        draft.kind.clone_from(&kind);
                        hook.validate_proposal_entity(&draft)?;
                    }
                    let args = serde_json::json!({
                        "kind": kind,
                        "name": entity.name,
                        "description": entity.description,
                        "properties": entity.properties,
                        "tags": entity.tags,
                    });
                    let plan = prepare_add_entity(&self.runtime, token, &args).await?;
                    let entity_id = match &plan {
                        AtomicOpPlan::AddEntity(plan) => plan.entity_id(),
                        _ => unreachable!("prepare_add_entity returned a different plan variant"),
                    };
                    Ok(PreparedApply::Atomic {
                        plans: vec![plan],
                        created_records: vec![PendingCreatedRecord::Id(entity_id)],
                    })
                }
                ProposalChangeset::UpdateEntity { id, patch } => {
                    let entity_id = Uuid::from_u128(id.to_u128());
                    let entity = self.runtime.get_entity(token, entity_id).await?;
                    refuse_registry_tags(&entity.tags, "update")?;
                    refuse_registry_tags(patch.tags.as_deref().unwrap_or_default(), "update")?;
                    // ADR-014 parity with the direct update surface: a set
                    // validates + normalizes against the registered
                    // vocabulary for the entity's kind; a clear passes
                    // through untouched.
                    let entity_type = match &patch.entity_type {
                        Some(Some(raw)) => {
                            Some(crate::handlers::validate_entity_type(
                                &entity.kind,
                                Some(raw.as_str()),
                                registry,
                            )?)
                        }
                        other => other.clone(),
                    };
                    let plan = prepare_update_entity_plan(
                        &self.runtime,
                        token,
                        entity_id,
                        EntityPatch {
                            name: patch.name.clone(),
                            description: patch.description.clone(),
                            properties: patch.properties.clone(),
                            tags: patch.tags.clone(),
                            entity_type,
                        },
                        // ADR-221 section 3: an approved change set renames
                        // as the `update` verb does by default, keeping the
                        // old name as a `rename` alias.
                        &khive_runtime::EntityAliasChange::default().keeping_old_name(true),
                    )
                    .await?;
                    Ok(PreparedApply::Atomic {
                        plans: vec![plan],
                        created_records: vec![],
                    })
                }
                ProposalChangeset::AddEdge {
                    source,
                    target,
                    relation,
                    weight,
                    metadata,
                } => {
                    let source_id = Uuid::from_u128(source.to_u128());
                    let target_id = Uuid::from_u128(target.to_u128());
                    let relation = crate::handlers::parse_relation(relation.as_str())?;
                    let args = serde_json::json!({
                        "source_id": source_id,
                        "target_id": target_id,
                        "relation": relation.as_str(),
                        "weight": weight.map(f64::from),
                        "metadata": metadata,
                    });
                    let plan = prepare_op(&self.runtime, token, "link", &args).await?;
                    let (source_id, target_id) = match &plan {
                        AtomicOpPlan::Link(plan) => (plan.source_id(), plan.target_id()),
                        _ => unreachable!("link prepare returned a different plan variant"),
                    };
                    Ok(PreparedApply::Atomic {
                        plans: vec![plan],
                        created_records: vec![PendingCreatedRecord::Edge {
                            source_id,
                            target_id,
                            relation,
                        }],
                    })
                }
                ProposalChangeset::RetireEdge {
                    source,
                    target,
                    relation,
                } => {
                    let edge_id = self.live_edge_id(token, source, target, relation).await?;
                    // Soft delete, the `delete` default: `restore` brings the edge back.
                    let plan = prepare_op(
                        &self.runtime,
                        token,
                        "delete",
                        &serde_json::json!({ "id": edge_id }),
                    )
                    .await?;
                    Ok(PreparedApply::Atomic {
                        plans: vec![plan],
                        created_records: vec![],
                    })
                }
                ProposalChangeset::SupersedeEdge { old, new } => {
                    let old_id = self
                        .live_edge_id(token, &old.source, &old.target, &old.relation)
                        .await?;
                    let retire = prepare_op(
                        &self.runtime,
                        token,
                        "delete",
                        &serde_json::json!({ "id": old_id }),
                    )
                    .await?;
                    let relation = crate::handlers::parse_relation(new.relation.as_str())?;
                    let args = serde_json::json!({
                        "source_id": Uuid::from_u128(new.source.to_u128()),
                        "target_id": Uuid::from_u128(new.target.to_u128()),
                        "relation": relation.as_str(),
                        "weight": new.weight.map(f64::from),
                        "metadata": new.metadata,
                    });
                    let add = prepare_op(&self.runtime, token, "link", &args).await?;
                    let (source_id, target_id) = match &add {
                        AtomicOpPlan::Link(plan) => (plan.source_id(), plan.target_id()),
                        _ => unreachable!("link prepare returned a different plan variant"),
                    };
                    // One unit: the retirement and the new edge commit together or not at all.
                    Ok(PreparedApply::Atomic {
                        plans: vec![retire, add],
                        created_records: vec![PendingCreatedRecord::Edge {
                            source_id,
                            target_id,
                            relation,
                        }],
                    })
                }
                ProposalChangeset::AddNote { note } => {
                    let kind =
                        crate::handlers::canonical_note_kind(note.kind.as_str(), registry)?;
                    budget.consume_new_entry()?;
                    check_note_proposal_admission(note, &kind, registry)?;
                    let args = serde_json::json!({
                        "kind": kind,
                        "name": note.name,
                        "content": note.content,
                        "properties": note.properties,
                    });
                    let plan = prepare_add_note(&self.runtime, token, &args).await?;
                    let note_id = match &plan {
                        AtomicOpPlan::AddNote(plan) => plan.note_id(),
                        _ => unreachable!("prepare_add_note returned a different plan variant"),
                    };
                    Ok(PreparedApply::Atomic {
                        plans: vec![plan],
                        created_records: vec![PendingCreatedRecord::Id(note_id)],
                    })
                }
                ProposalChangeset::MergeEntities { into, from } => {
                    let into_id = Uuid::from_u128(into.to_u128());
                    let from_id = Uuid::from_u128(from.to_u128());
                    let into_entity = self.runtime.get_entity(token, into_id).await?;
                    let from_entity = self.runtime.get_entity(token, from_id).await?;
                    refuse_registry_tags(&into_entity.tags, "merge")?;
                    refuse_registry_tags(&from_entity.tags, "merge")?;
                    Ok(PreparedApply::CanonicalMerge {
                        into_id,
                        from_id,
                    })
                }
                ProposalChangeset::SupersedeEntity { old, new } => {
                    self.validate_supersede_entity_preconditions(token, changeset)
                        .await?;
                    let old_id = Uuid::from_u128(old.to_u128());
                    let new_id = Uuid::from_u128(new.to_u128());
                    let args = serde_json::json!({
                        "source_id": new_id,
                        "target_id": old_id,
                        "relation": EdgeRelation::Supersedes.as_str(),
                    });
                    let plan = prepare_op(&self.runtime, token, "link", &args).await?;
                    Ok(PreparedApply::Atomic {
                        plans: vec![plan],
                        created_records: vec![],
                    })
                }
                ProposalChangeset::Compound { steps } => match steps.as_slice() {
                    [] => Ok(PreparedApply::Atomic {
                        plans: vec![],
                        created_records: vec![],
                    }),
                    [step] => self.prepare_changeset(token, step, registry, budget).await,
                    _ => Err(RuntimeError::InvalidInput(
                        "multi-step Compound proposals are not supported until atomic proposal apply is available"
                            .to_string(),
                    )),
                },
            }
        })
    }

    /// The id of the live edge with this natural key, read through the caller's
    /// visible namespaces. A symmetric relation matches either endpoint order.
    async fn live_edge_id(
        &self,
        token: &NamespaceToken,
        source: &Id128,
        target: &Id128,
        relation: &khive_types::EdgeRelation,
    ) -> Result<Uuid, RuntimeError> {
        let relation = crate::handlers::parse_relation(relation.as_str())?;
        let source_id = Uuid::from_u128(source.to_u128());
        let target_id = Uuid::from_u128(target.to_u128());
        let mut orders = vec![(source_id, target_id)];
        if relation.is_symmetric() && source_id != target_id {
            orders.push((target_id, source_id));
        }
        for (source, target) in orders {
            let found = self
                .runtime
                .list_edges(
                    token,
                    EdgeListFilter {
                        source_id: Some(source),
                        target_id: Some(target),
                        relations: vec![relation],
                        ..Default::default()
                    },
                    1,
                    0,
                )
                .await?
                .into_iter()
                .next();
            if let Some(edge) = found {
                return Ok(edge.id.0);
            }
        }
        Err(RuntimeError::NotFound(format!(
            "no live {} edge from {source_id} to {target_id}",
            relation.as_str()
        )))
    }

    async fn resolve_created_records(
        &self,
        token: &NamespaceToken,
        records: Vec<PendingCreatedRecord>,
    ) -> Result<Vec<Uuid>, RuntimeError> {
        let mut ids = Vec::with_capacity(records.len());
        for record in records {
            match record {
                PendingCreatedRecord::Id(id) => ids.push(id),
                PendingCreatedRecord::Edge {
                    source_id,
                    target_id,
                    relation,
                } => {
                    let edge = self
                        .runtime
                        .list_edges(
                            token,
                            EdgeListFilter {
                                source_id: Some(source_id),
                                target_id: Some(target_id),
                                relations: vec![relation],
                                ..Default::default()
                            },
                            1,
                            0,
                        )
                        .await?
                        .into_iter()
                        .next()
                        .ok_or_else(|| {
                            RuntimeError::Internal(
                                "committed proposal edge was not found by natural key".to_string(),
                            )
                        })?;
                    ids.push(edge.id.0);
                }
            }
        }
        Ok(ids)
    }

    /// Persist the applied projection and success event in one transaction.
    async fn finalize_apply_success(
        &self,
        token: &NamespaceToken,
        proposal_id: Uuid,
        created_records: Vec<Id128>,
        preimage: Option<khive_types::event::ProposalPreimageStatus>,
    ) {
        let payload = ProposalAppliedPayload {
            proposal_id: Id128::from_u128(proposal_id.as_u128()),
            applied_at: Timestamp::from_micros(chrono::Utc::now().timestamp_micros() as u64),
            applied_by: "system:propose-apply".to_string(),
            result: khive_types::ApplyResult::Success { created_records },
            preimage,
        };
        let Some(event) = Self::build_apply_event(token, proposal_id, payload) else {
            return;
        };
        match self
            .projection
            .applied_and_emit(token, proposal_id, event)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    proposal_id = %proposal_id,
                    "ProposalApplyWorker: applied projection CAS missed after successful apply; \
                     ProposalApplied success event suppressed"
                );
            }
            Err(e) => {
                tracing::warn!(
                    proposal_id = %proposal_id,
                    error = %e,
                    "ProposalApplyWorker: atomic applied projection/event finalization failed \
                     after successful apply; success event suppressed"
                );
            }
        }
    }

    /// Emit a `ProposalApplied` event with a failure result.
    async fn emit_apply_failed(
        &self,
        token: &NamespaceToken,
        proposal_id: Uuid,
        error: String,
        applied_step_count: u32,
        preimage: Option<khive_types::event::ProposalPreimageStatus>,
    ) {
        let payload = ProposalAppliedPayload {
            proposal_id: Id128::from_u128(proposal_id.as_u128()),
            applied_at: Timestamp::from_micros(chrono::Utc::now().timestamp_micros() as u64),
            applied_by: "system:propose-apply".to_string(),
            result: ApplyResult::Failed {
                error,
                applied_step_count,
            },
            preimage,
        };
        self.emit_apply_event(token, proposal_id, payload).await;
    }

    async fn emit_apply_event(
        &self,
        token: &NamespaceToken,
        proposal_id: Uuid,
        payload: ProposalAppliedPayload,
    ) {
        let Some(event) = Self::build_apply_event(token, proposal_id, payload) else {
            return;
        };

        let Ok(event_store) = self.runtime.events(token) else {
            tracing::warn!(
                proposal_id = %proposal_id,
                "ProposalApplyWorker: could not get event store to emit ProposalApplied"
            );
            return;
        };
        if let Err(e) = event_store.append_event(event).await {
            tracing::warn!(
                proposal_id = %proposal_id,
                error = %e,
                "ProposalApplyWorker: failed to emit ProposalApplied event (non-fatal)"
            );
        }
    }

    fn build_apply_event(
        token: &NamespaceToken,
        proposal_id: Uuid,
        payload: ProposalAppliedPayload,
    ) -> Option<khive_storage::event::Event> {
        let ns = token.namespace().as_str().to_owned();
        let payload_json = match serde_json::to_value(&payload) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(
                    proposal_id = %proposal_id,
                    error = %e,
                    "ProposalApplyWorker: failed to serialize ProposalAppliedPayload"
                );
                return None;
            }
        };
        let mut event = khive_storage::event::Event::new(
            &ns,
            "propose-apply",
            EventKind::ProposalApplied,
            khive_storage::SubstrateKind::Entity,
            "system:propose-apply",
        );
        event.payload = payload_json;
        event.aggregate_kind = Some("proposal".to_string());
        event.aggregate_id = Some(proposal_id);
        Some(event)
    }
}
