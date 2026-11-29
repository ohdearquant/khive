use khive_brain_core::BrainState;
use khive_storage::{
    AtomicUnitOp, SqlWriter, StorageCapability, StorageError, WriterTaskRequestState,
};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use super::{
    auto_feedback_result, BrainPack, CheckedAutoFeedback, FeedbackPlan, FeedbackPlanningSource,
};
use crate::persist::{
    append_feedback_on_writer, append_private_feedback_on_writer, feedback_snapshot,
    publish_feedback_snapshot, rebase_feedback_snapshot, store_feedback_snapshot,
    FeedbackEventWrite,
};
use crate::ENTITY_CACHE_CAPACITY;
use khive_runtime::error::BatchWriteContext;
use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};
use khive_runtime::{
    DomainDisposition, EventAttribution, Namespace, NamespaceToken, RuntimeError, VerbRegistry,
};
use serde::Deserialize;
use serde_json::{json, Value};

const MAX_ITEMS: usize = 100;
const VERB: &str = "brain.auto_feedback";
const MEMBER_OPERATION: &str = "brain.auto_feedback batch member";

pub(in crate::handlers) struct CheckedFeedbackBatch(Vec<CheckedAutoFeedback>);

struct CommittedFeedbackBatch {
    results: Vec<Value>,
    snapshot: Option<(BrainState, i64)>,
}

fn member_message(index: usize, message: &str) -> String {
    format!(
        "items[{index}]: {}",
        mask_for_redaction_surface(RedactionSurface::GateProbe, message)
    )
}

fn member_error(index: usize, error: RuntimeError) -> RuntimeError {
    match error {
        RuntimeError::NotFound(message) => RuntimeError::NotFound(member_message(index, &message)),
        RuntimeError::Storage(_) => RuntimeError::BatchMember {
            index,
            source: Box::new(error),
        },
        _ => RuntimeError::InvalidInput(member_message(index, &error.to_string())),
    }
}

fn member_storage_error(index: usize, error: RuntimeError) -> StorageError {
    match error {
        RuntimeError::Storage(error) => error,
        RuntimeError::NotFound(message) => StorageError::NotFound {
            capability: StorageCapability::Sql,
            resource: MEMBER_OPERATION,
            key: member_message(index, &message),
        },
        error => StorageError::InvalidInput {
            capability: StorageCapability::Sql,
            operation: MEMBER_OPERATION.into(),
            message: member_message(index, &error.to_string()),
        },
    }
}

fn rolled_back_member_error(error: &StorageError) -> Option<RuntimeError> {
    // Recover this member's type only after the transaction owner establishes
    // rollback. Keep unknown or other storage failures in their original envelope.
    match error.without_sqlite_write_stage() {
        StorageError::WriterTaskRequestFailed {
            request_state: WriterTaskRequestState::TransactionRolledBack,
            source,
            ..
        } => rolled_back_member_error(source),
        StorageError::NotFound { resource, key, .. } if *resource == MEMBER_OPERATION => {
            Some(RuntimeError::NotFound(key.clone()))
        }
        StorageError::InvalidInput {
            operation, message, ..
        } if operation == MEMBER_OPERATION => Some(RuntimeError::InvalidInput(message.clone())),
        _ => None,
    }
}

impl BrainPack {
    pub(in crate::handlers) async fn check_auto_feedback_batch(
        &self,
        token: &NamespaceToken,
        params: Value,
        registry: &VerbRegistry,
    ) -> Result<CheckedFeedbackBatch, RuntimeError> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct BatchParams {
            items: Vec<Value>,
            namespace: Option<String>,
        }
        if !params.get("items").is_some_and(Value::is_array) {
            return Err(RuntimeError::InvalidInput(format!(
                "{VERB}: items must be an array"
            )));
        }
        if params.get("namespace") == Some(&Value::Null) {
            return Err(RuntimeError::InvalidInput(
                "batch namespace must be a string".into(),
            ));
        }
        let BatchParams { items, namespace }: BatchParams = serde_json::from_value(params)
            .map_err(|error| {
                RuntimeError::InvalidInput(
                    mask_for_redaction_surface(RedactionSurface::GateProbe, &error.to_string())
                        .into_owned(),
                )
            })?;
        if items.len() > MAX_ITEMS {
            return Err(RuntimeError::InvalidInput(format!(
                "{VERB}: items exceeds the {MAX_ITEMS} item cap"
            )));
        }
        if let Some(explicit) = namespace.as_deref() {
            let requested = Namespace::parse(explicit).map_err(|_| {
                RuntimeError::InvalidInput("invalid feedback batch namespace".into())
            })?;
            if &requested != token.namespace() {
                return Err(RuntimeError::InvalidInput(
                    "feedback batch namespace does not match its token".into(),
                ));
            }
        }
        // Shape validation, member authorization and KG resolution use no
        // Brain state. Profile, ledger and fold checks use the loaded writer
        // snapshot below, under one dispatch gate for the entire batch.
        let mut checked = Vec::with_capacity(items.len());
        for (index, item) in items.into_iter().enumerate() {
            if let Some(value) = item.get("namespace") {
                let member_namespace = value.as_str().ok_or_else(|| {
                    RuntimeError::InvalidInput(format!(
                        "items[{index}]: namespace must be a string"
                    ))
                })?;
                if namespace.as_deref() != Some(member_namespace) {
                    return Err(RuntimeError::InvalidInput(format!(
                        "items[{index}]: use the same namespace as the batch"
                    )));
                }
            }
            registry
                .authorize_brain_auto_feedback_member(token, item.clone(), index)
                .await?;
            checked.push(
                self.check_auto_feedback(token, item, registry)
                    .await
                    .map_err(|error| member_error(index, error))?,
            );
        }
        Ok(CheckedFeedbackBatch(checked))
    }

    pub(in crate::handlers) async fn commit_auto_feedback_batch(
        &self,
        token: &NamespaceToken,
        CheckedFeedbackBatch(items): CheckedFeedbackBatch,
    ) -> Result<Value, RuntimeError> {
        if items
            .iter()
            .all(|item| matches!(item, CheckedAutoFeedback::Ready(_)))
        {
            let results: Vec<_> = items
                .into_iter()
                .filter_map(|item| match item {
                    CheckedAutoFeedback::Ready(result) => Some(result),
                    _ => None,
                })
                .collect();
            return Ok(json!({"results": results}));
        }

        if items
            .iter()
            .any(|item| matches!(item, CheckedAutoFeedback::Unjudged { .. }))
        {
            // Unjudged singleton appends initialize and check the scoped event
            // store before entering its append transaction. Keep that check
            // here while writing the event on the applying batch writer.
            self.runtime.events(token)?;
        }
        let namespace = token.namespace().as_str().to_owned();
        let (version, snapshot) = feedback_snapshot(&self.persistence, &self.state, &namespace);
        let transaction_token = token.clone();
        let attribution = EventAttribution::from_token(token);
        // Only an error returned by a member establishes its position. Opening,
        // rebasing and committing the batch can fail independently.
        let failed_member = Arc::new(OnceLock::new());
        let member_position = Arc::clone(&failed_member);
        let op: AtomicUnitOp = Box::new(move |writer| {
            Box::pin(async move {
                let namespace = transaction_token.namespace().as_str();
                let (mut proposed, mut version) = rebase_feedback_snapshot(
                    writer,
                    namespace,
                    version,
                    snapshot,
                    ENTITY_CACHE_CAPACITY,
                )
                .await?;
                let previous_version = version;
                let mut results = Vec::with_capacity(items.len());
                for (index, item) in items.into_iter().enumerate() {
                    let result = Self::write_feedback_batch_member(
                        writer,
                        &transaction_token,
                        &attribution,
                        &mut proposed,
                        &mut version,
                        item,
                    )
                    .await
                    .map_err(|error| {
                        let _ = member_position.set(index);
                        member_storage_error(index, error)
                    })?;
                    results.push(result);
                }
                let snapshot = match version {
                    Some(version) if Some(version) != previous_version => {
                        store_feedback_snapshot(writer, namespace, &proposed, version).await?;
                        Some((proposed, version))
                    }
                    _ => None,
                };
                Ok(Box::new(CommittedFeedbackBatch { results, snapshot })
                    as Box<dyn std::any::Any + Send>)
            })
        });
        let boxed =
            self.runtime.sql().atomic_unit(op).await.map_err(
                |error| match rolled_back_member_error(&error) {
                    Some(source) => RuntimeError::BatchWrite {
                        context: Box::new(BatchWriteContext {
                            source: Box::new(source),
                            disposition: DomainDisposition::NotCommitted,
                            admission: None,
                        }),
                    },
                    None => {
                        // A cleanup failure can supersede the original member
                        // error. Only report its position after a proven rollback.
                        let index = failed_member.get().copied().filter(|_| {
                            matches!(
                                error.without_sqlite_write_stage(),
                                StorageError::WriterTaskRequestFailed {
                                    request_state: WriterTaskRequestState::TransactionRolledBack,
                                    ..
                                }
                            )
                        });
                        match index {
                            Some(index) => RuntimeError::BatchMember {
                                index,
                                source: Box::new(RuntimeError::atomic_write_failure(error)),
                            },
                            None => error.into(),
                        }
                    }
                },
            )?;
        let CommittedFeedbackBatch { results, snapshot } =
            *boxed.downcast::<CommittedFeedbackBatch>().map_err(|_| {
                RuntimeError::Internal("invalid feedback batch transaction outcome".into())
            })?;
        if let Some((proposed, version)) = snapshot {
            publish_feedback_snapshot(&self.persistence, &self.state, namespace, proposed, version);
        }
        Ok(json!({"results": results}))
    }

    async fn write_feedback_batch_member(
        writer: &mut dyn SqlWriter,
        token: &NamespaceToken,
        attribution: &EventAttribution,
        state: &mut BrainState,
        version: &mut Option<i64>,
        item: CheckedAutoFeedback,
    ) -> Result<Value, RuntimeError> {
        let started = Instant::now();
        let namespace = token.namespace().as_str();
        let context = FeedbackPlanningSource::Transaction {
            state: &*state,
            writer: &mut *writer,
            started,
        };
        match item {
            CheckedAutoFeedback::Ready(result) => Ok(result),
            CheckedAutoFeedback::Unjudged {
                checked,
                result_count,
            } => {
                let (event, result) =
                    Self::plan_unjudged_feedback(token, *checked, context).await?;
                khive_db::stores::event::append_event_on_writer(writer, &attribution.stamp(event))
                    .await?;
                Ok(auto_feedback_result(result, result_count))
            }
            CheckedAutoFeedback::Judged {
                checked,
                result_count,
            } => {
                let plan = Self::plan_feedback_from(token, *checked, VERB, context).await?;
                let result = match plan {
                    FeedbackPlan::Ready(result) => result,
                    FeedbackPlan::Write(plan) => {
                        let now_us = chrono::Utc::now().timestamp_micros();
                        let commit_at = version
                            .map_or(now_us, |previous| now_us.max(previous.saturating_add(1)));
                        let profile = plan.receipt.effective_profile.as_deref();
                        // The no-profile singleton emits a forced-zero event at
                        // its own time and does not advance a profile snapshot.
                        let event_at = match (&plan.write, profile) {
                            (FeedbackEventWrite::Gated { event, .. }, None) => event.created_at,
                            _ => commit_at,
                        };
                        let event = append_feedback_on_writer(
                            writer,
                            namespace,
                            attribution,
                            profile.unwrap_or("__unattributed__"),
                            plan.write,
                            event_at,
                        )
                        .await?;
                        if let (Some(profile), Some(event)) = (profile, event.as_ref()) {
                            crate::apply_feedback_signal(
                                state,
                                profile,
                                &crate::event::interpret(event),
                            );
                            append_private_feedback_on_writer(
                                writer, namespace, profile, event, commit_at,
                            )
                            .await?;
                            *version = Some(commit_at);
                        }
                        plan.receipt.result(event)
                    }
                };
                Ok(auto_feedback_result(result, result_count))
            }
        }
    }
}
