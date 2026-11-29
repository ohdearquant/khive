use super::*;

/// The unit's error for a step that failed with `error`. A storage error keeps its
/// type, so a request deadline or an admission refusal reaches the caller as a
/// timeout; any other failure is reported as a driver error naming the step.
pub(super) fn unit_err(step: &'static str, error: RuntimeError) -> khive_storage::StorageError {
    match error {
        RuntimeError::Storage(error) => error,
        other => {
            khive_storage::StorageError::driver(khive_storage::StorageCapability::Sql, step, other)
        }
    }
}

/// Revalidate and commit every feedback side effect against one rebased snapshot.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn persist_feedback_state_mutation(
    sql: &dyn SqlAccess,
    token: &NamespaceToken,
    tracker: &Mutex<PersistenceTracker>,
    state: &Mutex<BrainState>,
    profile_id: String,
    event_write: FeedbackEventWrite,
    entity_capacity: usize,
    apply: impl FnOnce(&mut BrainState, &BrainSignal) + Send + 'static,
) -> Result<Option<Event>, RuntimeError> {
    let namespace = token.namespace().as_str().to_string();
    let now_us = chrono::Utc::now().timestamp_micros();
    let (local_version, local_snapshot) = feedback_snapshot(tracker, state, &namespace);

    let namespace_for_op = namespace.clone();
    let attribution_for_op = EventAttribution::from_token(token);
    let profile_id_for_op = profile_id;
    let op: khive_storage::AtomicUnitOp = Box::new(move |writer| {
        Box::pin(async move {
            let (mut proposed, previous_updated_at) = rebase_feedback_snapshot(
                writer,
                &namespace_for_op,
                local_version,
                local_snapshot,
                entity_capacity,
            )
            .await?;

            match proposed.profiles.get(&profile_id_for_op) {
                None => {
                    return Ok(
                        Box::new(FeedbackMutationOutcome::Rejected(RuntimeError::NotFound(
                            format!(
                                "serving profile {:?} not found in profile registry",
                                profile_id_for_op
                            ),
                        ))) as Box<dyn std::any::Any + Send>,
                    );
                }
                Some(record)
                    if record.lifecycle == khive_brain_core::ProfileLifecycle::Archived =>
                {
                    return Ok(Box::new(FeedbackMutationOutcome::Rejected(
                        RuntimeError::InvalidInput(format!(
                            "serving profile {:?} is archived; feedback cannot credit archived profiles",
                            profile_id_for_op
                        )),
                    )) as Box<dyn std::any::Any + Send>);
                }
                Some(_) => {}
            }

            let commit_at_us = previous_updated_at
                .map(|updated_at| now_us.max(updated_at.saturating_add(1)))
                .unwrap_or(now_us);
            let Some(event) = append_feedback_on_writer(
                writer,
                &namespace_for_op,
                &attribution_for_op,
                &profile_id_for_op,
                event_write,
                commit_at_us,
            )
            .await?
            else {
                return Ok(
                    Box::new(FeedbackMutationOutcome::Deduped) as Box<dyn std::any::Any + Send>
                );
            };
            let signal = interpret(&event);
            apply(&mut proposed, &signal);
            append_private_feedback_on_writer(
                writer,
                &namespace_for_op,
                &profile_id_for_op,
                &event,
                commit_at_us,
            )
            .await?;
            store_feedback_snapshot(writer, &namespace_for_op, &proposed, commit_at_us).await?;

            Ok(Box::new(FeedbackMutationOutcome::Committed {
                event,
                state: Box::new(proposed),
                snapshot_version: commit_at_us,
            }) as Box<dyn std::any::Any + Send>)
        })
    });

    let boxed = sql.atomic_unit(op).await?;
    let outcome = *boxed
        .downcast::<FeedbackMutationOutcome>()
        .expect("persist_feedback_state_mutation must return FeedbackMutationOutcome");

    match outcome {
        FeedbackMutationOutcome::Rejected(error) => Err(error),
        FeedbackMutationOutcome::Deduped => Ok(None),
        FeedbackMutationOutcome::Committed {
            event,
            state: proposed,
            snapshot_version,
        } => {
            publish_feedback_snapshot(tracker, state, namespace, *proposed, snapshot_version);
            Ok(Some(event))
        }
    }
}

pub(crate) fn feedback_snapshot(
    tracker: &Mutex<PersistenceTracker>,
    state: &Mutex<BrainState>,
    namespace: &str,
) -> (Option<i64>, BrainStateSnapshot) {
    let tracker = tracker.lock().unwrap();
    let version = tracker.snapshot_version(namespace);
    let snapshot = state.lock().unwrap().to_snapshot();
    (version, snapshot)
}

pub(crate) async fn rebase_feedback_snapshot(
    writer: &mut dyn SqlWriter,
    namespace: &str,
    local_version: Option<i64>,
    local_snapshot: BrainStateSnapshot,
    entity_capacity: usize,
) -> khive_storage::StorageResult<(BrainState, Option<i64>)> {
    rebase_snapshot_on_writer(
        writer,
        namespace,
        local_version,
        local_snapshot,
        entity_capacity,
        (
            "brain_feedback_load_snapshot_version",
            "brain_feedback_load_snapshot",
        ),
        unit_err,
    )
    .await
}

pub(crate) async fn append_feedback_on_writer(
    writer: &mut dyn SqlWriter,
    namespace: &str,
    attribution: &EventAttribution,
    profile_id: &str,
    event_write: FeedbackEventWrite,
    commit_at_us: i64,
) -> khive_storage::StorageResult<Option<Event>> {
    let event = match event_write {
        FeedbackEventWrite::Direct(event) => {
            let mut event = attribution.stamp(event);
            event.created_at = commit_at_us;
            khive_db::stores::event::append_event_on_writer(writer, &event).await?;
            event
        }
        FeedbackEventWrite::Graded {
            event,
            scorer_run_id,
            serve_ledger_id,
            grade,
        } => {
            let claimed = crate::fold_gate::claim_dedup_within_tx(
                writer,
                &scorer_run_id,
                &serve_ledger_id,
                commit_at_us,
            )
            .await
            .map_err(|e| unit_err("brain_feedback_claim_scorer_dedup", e))?;
            if !claimed {
                return Ok(None);
            }
            let mut event = attribution.stamp(event);
            event.created_at = commit_at_us;
            khive_db::stores::event::append_event_on_writer(writer, &event).await?;
            crate::serve_ledger::backfill_grade_on_writer(
                writer,
                &serve_ledger_id,
                &grade,
                commit_at_us,
                &scorer_run_id,
            )
            .await
            .map_err(|e| unit_err("brain_feedback_backfill_grade", e))?;
            event
        }
        FeedbackEventWrite::Gated {
            mut event,
            target_id,
            gate_mode,
            gate_now_us,
            dedup_key,
            grade,
        } => {
            event.created_at = commit_at_us;
            let dedup_ref = dedup_key
                .as_ref()
                .map(|(scorer, ledger)| (scorer.as_str(), ledger.as_str()));
            let outcome = crate::fold_gate::apply_gate_and_append_within_tx(
                writer,
                namespace,
                attribution,
                profile_id,
                &target_id,
                gate_mode,
                gate_now_us,
                dedup_ref,
                grade.as_deref(),
                move |fold_outcome, forced_zero| {
                    let (effective_weight, mass_before, mass_after) = match fold_outcome {
                        Some(outcome) => (
                            outcome.effective_weight,
                            outcome.mass_before,
                            outcome.mass_after,
                        ),
                        None => (0.0, 0.0, 0.0),
                    };
                    event.payload["gate"] = serde_json::json!({
                        "effective_weight": effective_weight,
                        "mass_before": mass_before,
                        "mass_after": mass_after,
                        "forced_zero_weight": forced_zero,
                    });
                    event
                },
            )
            .await
            .map_err(|e| unit_err("brain_feedback_gate_and_append", e))?;
            match outcome {
                crate::fold_gate::GateAndAppendOutcome::Deduped => {
                    return Ok(None);
                }
                crate::fold_gate::GateAndAppendOutcome::Applied(result) => result.event,
            }
        }
    };
    Ok(Some(event))
}

pub(crate) async fn append_private_feedback_on_writer(
    writer: &mut dyn SqlWriter,
    namespace: &str,
    profile_id: &str,
    event: &Event,
    commit_at_us: i64,
) -> khive_storage::StorageResult<()> {
    let payload = serde_json::to_value(event).map_err(|e| {
        khive_storage::StorageError::driver(
            khive_storage::StorageCapability::Sql,
            "brain_feedback_serialize_private_event",
            e,
        )
    })?;
    append_brain_event_on_writer(
        writer,
        namespace,
        profile_id,
        &event.verb,
        &payload,
        commit_at_us,
    )
    .await
    .map_err(|e| unit_err("brain_feedback_append_private_event", e))
}

pub(crate) async fn store_feedback_snapshot(
    writer: &mut dyn SqlWriter,
    namespace: &str,
    proposed: &BrainState,
    commit_at_us: i64,
) -> khive_storage::StorageResult<()> {
    let snapshot_json = proposed.to_snapshot_json().map_err(|e| {
        khive_storage::StorageError::driver(
            khive_storage::StorageCapability::Sql,
            "brain_feedback_serialize_snapshot",
            e,
        )
    })?;
    upsert_snapshot_json_on_writer(writer, namespace, snapshot_json, commit_at_us)
        .await
        .map_err(|e| unit_err("brain_feedback_upsert_snapshot", e))
}

pub(crate) fn publish_feedback_snapshot(
    tracker: &Mutex<PersistenceTracker>,
    state: &Mutex<BrainState>,
    namespace: String,
    proposed: BrainState,
    version: i64,
) {
    let mut tracker = tracker.lock().unwrap();
    if !matches!(tracker.snapshot_version(&namespace), Some(current) if current > version) {
        *state.lock().unwrap() = proposed;
        tracker.mark_loaded_at(namespace, Some(version));
    }
}
