use std::sync::Arc;

use khive_gate::{GateDecision, GateRequest};
use khive_storage::EventStore;
use khive_types::{EventOutcome, Namespace};
use serde_json::Value;

use crate::error::RuntimeError;
use crate::runtime::NamespaceToken;
use crate::KhiveRuntime;

use super::{
    append_audit_event_best_effort, audit_admission_refused_obligation_count,
    audit_admission_refused_obligation_last_at_ms, audit_admission_unresolved_obligation_count,
    audit_admission_unresolved_obligation_last_at_ms, audit_retry_exhausted_obligation_count,
    audit_retry_exhausted_obligation_last_at_ms, build_audit_storage_event, fold_audit_obligation,
    masked_audit_event, observe_bindings, stamp_observed_bindings, VerbRegistry,
    AUDIT_PERSISTENCE_SKIPPED_READ_ONLY,
};
#[cfg(doc)]
use super::{PackRegistry, RequestIdentity, VerbCategory, VerbRegistryBuilder};

impl VerbRegistry {
    /// Intercept registered search with the ordinary registry's read projection.
    ///
    /// The existing intercept owns authorization and audit exactly once. Its
    /// coordinator read projection remains unchanged; this callback preserves
    /// the ordinary registry's local primary and implicit actor visibility.
    /// Missing or disabled owners fall through to ordinary dispatch unchanged.
    pub async fn dispatch_search_with_registry_scope<'a, M, F, Fut>(
        &'a self,
        params: &serde_json::Value,
        identity: Option<&crate::RequestIdentity>,
        dispatch: F,
    ) -> Option<Result<crate::InterceptedDispatchResult<M>, crate::DispatchError>>
    where
        F: FnOnce(&'a dyn crate::PackRuntime, crate::NamespaceToken) -> Fut,
        Fut: std::future::Future<
            Output = Result<crate::InterceptedDispatchResult<M>, crate::RuntimeError>,
        >,
    {
        if self.is_verb_disabled("search") {
            return None;
        }
        let owner: &'a dyn crate::PackRuntime = self
            .packs
            .iter()
            .find(|pack| {
                pack.handlers()
                    .iter()
                    .any(|handler| handler.name == "search")
            })?
            .as_ref();
        Some(
            self.dispatch_intercepted_with_token_and_disposition(
                "search",
                params,
                identity,
                move |gate_token| async move {
                    // A call under a request scope already reads exactly that
                    // scope's set (ADR-007).
                    let token = if gate_token.gate_explicit_namespace().is_some()
                        || gate_token.request_scope().is_some()
                    {
                        gate_token
                    } else {
                        let mut visible = match identity {
                            Some(identity) => identity.parsed_visible_namespaces()?,
                            None => self.visible_namespaces.clone(),
                        };
                        if let Some(namespace) = gate_token
                            .actor()
                            .binding_id()
                            .filter(|id| *id != Namespace::LOCAL)
                            .and_then(|id| Namespace::parse(id).ok())
                        {
                            visible.push(namespace);
                        }
                        visible.push(Namespace::local());
                        NamespaceToken::mint_with_visibility(
                            Namespace::local(),
                            visible,
                            gate_token.actor().clone(),
                        )
                        .with_gate_namespace(gate_token.gate_namespace().clone())
                        .with_gate_explicit_namespace(
                            gate_token.gate_explicit_namespace().map(str::to_owned),
                        )
                        .with_request_id(gate_token.request_id())
                        .with_owned_namespaces(gate_token.owned_namespaces().to_vec())
                        .with_process_ref(gate_token.process_ref().map(str::to_owned))
                    };
                    dispatch(owner, token).await
                },
            )
            .await,
        )
    }

    /// The KG read inventory across configured backends, when one is set.
    pub(crate) fn kg_read_resolver(&self) -> Option<&crate::kg_read::KgReadResolver> {
        self.kg_read_resolver.as_deref()
    }

    /// Select the owning pack's backend for a note-kind KG read. The caller
    /// keeps its already-authorized token; this only selects storage.
    pub fn kg_note_read_runtime_for_kind<'a>(
        &'a self,
        runtime: &'a KhiveRuntime,
        kind: &str,
    ) -> &'a KhiveRuntime {
        let Some(resolver) = &self.kg_read_resolver else {
            return runtime;
        };
        let Some(owner) = self
            .packs
            .iter()
            .find(|pack| pack.note_kinds().contains(&kind))
        else {
            return runtime;
        };
        resolver.runtime_for_pack(owner.name())
    }

    /// Resolve a KG entity/note handle across the configured backend inventory.
    ///
    /// The caller must supply its dispatch-authorized token. By-ID reads do not
    /// filter the stored namespace (ADR-007); no new token is minted here. With
    /// ordinary single-runtime registration, retain the supplied runtime's
    /// existing behavior. This does not route mutations or pack-private records.
    pub async fn resolve_kg_read_by_id(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        id: uuid::Uuid,
        include_deleted: bool,
    ) -> Result<Option<crate::Resolved>, RuntimeError> {
        match &self.kg_read_resolver {
            Some(resolver) => resolver.by_id(token, id, include_deleted).await,
            None if include_deleted => runtime.resolve_by_id_including_deleted(token, id).await,
            None => runtime.resolve_by_id(token, id).await,
        }
    }

    /// Find the unique configured backend holding an entity for deletion.
    /// Includes tombstones so soft deletion cannot hide a duplicate owner.
    /// The dispatch-authorized token is preserved; lookup is namespace-agnostic.
    pub async fn resolve_entity_delete_runtime(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        id: uuid::Uuid,
    ) -> Result<Option<KhiveRuntime>, RuntimeError> {
        match &self.kg_read_resolver {
            Some(resolver) => resolver.entity_runtime(token, id).await,
            None => {
                let store = runtime.entities(token)?;
                let entity = store.get_entity_including_deleted(id).await?;
                Ok(entity.map(|_| runtime.clone()))
            }
        }
    }

    /// Clean main-backend attachments after no live or tombstoned owner remains.
    /// A live or tombstoned entity on any configured backend keeps its roots.
    pub async fn cleanup_deleted_entity_attachments(
        &self,
        runtime: &KhiveRuntime,
        token: &NamespaceToken,
        id: uuid::Uuid,
    ) -> Result<bool, RuntimeError> {
        if self
            .resolve_entity_delete_runtime(runtime, token, id)
            .await?
            .is_some()
        {
            return Ok(false);
        }
        runtime.delete_entity_attachments_on_core(id).await
    }

    /// Recheck a merged-entity read against the kept id before returning it.
    /// The submitted argument shape is the verb's ordinary shape with the
    /// effective id substituted. The dispatch's original check remains its
    /// own audit row; this consultation records the effective target as a
    /// second row without changing the public GateRequest schema.
    pub async fn authorize_effective_kg_read(
        &self,
        token: &NamespaceToken,
        verb: &str,
        mut effective_args: Value,
        effective_id: uuid::Uuid,
    ) -> Result<(), RuntimeError> {
        if let Some(namespace) = token.gate_explicit_namespace() {
            effective_args["namespace"] = Value::String(namespace.to_owned());
        }
        let gate_req = token.scope_gate_request(GateRequest::new(
            token.actor().clone(),
            token.gate_namespace().clone(),
            verb,
            effective_args,
        ));
        self.authorize_secondary_kg_operation(token, gate_req, Some(effective_id))
            .await
    }

    /// Authorize one feedback item using the bulk request's resolved Gate identity.
    /// The successful wrapper audit accounts for allowed items together.
    pub async fn authorize_brain_auto_feedback_member(
        &self,
        token: &NamespaceToken,
        mut args: Value,
        index: usize,
    ) -> Result<(), RuntimeError> {
        let verb = "brain.auto_feedback";
        let object = args.as_object_mut().ok_or_else(|| {
            RuntimeError::InvalidInput(format!("items[{index}] must be an object"))
        })?;
        if let Some(namespace) = token.gate_explicit_namespace() {
            object.insert("namespace".to_owned(), Value::String(namespace.to_owned()));
        }
        let request = token.scope_gate_request(GateRequest::new(
            token.actor().clone(),
            token.gate_namespace().clone(),
            verb,
            args,
        ));
        match khive_gate::check_with_mailbox_policy(self.gate.as_ref(), &request) {
            Ok(GateDecision::Allow { .. }) => Ok(()),
            Ok(decision @ GateDecision::Deny { .. }) => {
                let audit = masked_audit_event(&request, &decision, self.gate.impl_name());
                tracing::info!(audit_event = %serde_json::to_string(&audit).unwrap_or_default(), member_index = index, "gate.check");
                let receipt = if let Some(store) = &self.event_store {
                    let mut event = build_audit_storage_event(
                        &request,
                        &audit,
                        EventOutcome::Denied,
                        Some(crate::cost_unit::base_resource_payload(token.request_id())),
                    );
                    event.payload["member_index"] = serde_json::json!(index);
                    self.append_gate_denied_row(store, event, verb).await
                } else {
                    crate::error::DenialReceipt::no_store()
                };
                let reason = audit.deny_reason.as_deref().unwrap_or("denied");
                Err(RuntimeError::PermissionDenied {
                    verb: verb.to_owned(),
                    reason: format!("items[{index}]: {reason}"),
                    receipt: Box::new(receipt),
                })
            }
            Err(error) => match self
                .gate_unavailable_error(&request, &error, token.request_id(), None)
                .await
            {
                RuntimeError::GateUnavailable { verb, reason } => {
                    Err(RuntimeError::GateUnavailable {
                        verb,
                        reason: format!("items[{index}]: {reason}"),
                    })
                }
                other => Err(other),
            },
        }
    }

    /// Check the canonical wrapper for a proposal worker using its applying caller.
    pub async fn authorize_canonical_changeset(
        &self,
        token: &NamespaceToken,
        delta: &str,
    ) -> Result<(), RuntimeError> {
        let verb = "apply_changeset";
        if self.is_verb_disabled(verb) {
            return Err(self.unknown_verb_error(verb));
        }
        let mut args = serde_json::json!({"delta": delta});
        if let Some(namespace) = token.gate_explicit_namespace() {
            args["namespace"] = Value::String(namespace.to_owned());
        }
        let request = token.scope_gate_request(GateRequest::new(
            token.actor().clone(),
            token.gate_namespace().clone(),
            verb,
            args,
        ));
        self.authorize_secondary_kg_operation(token, request, None)
            .await
    }

    pub(crate) async fn authorize_canonical_operation(
        &self,
        token: &NamespaceToken,
        verb: &str,
        mut args: Value,
        target_id: uuid::Uuid,
    ) -> Result<NamespaceToken, RuntimeError> {
        if !matches!(verb, "create" | "link" | "update" | "delete" | "restore") {
            return Err(RuntimeError::InvalidInput(
                "unsupported canonical constituent verb".into(),
            ));
        }
        if self.is_verb_disabled(verb) {
            return Err(self.unknown_verb_error(verb));
        }
        if args.get("namespace").is_none() {
            if let Some(namespace) = token.gate_explicit_namespace() {
                args["namespace"] = Value::String(namespace.to_owned());
            }
        }
        let namespace = match args.get("namespace") {
            Some(Value::String(value)) => Namespace::parse(value)
                .map_err(|_| RuntimeError::InvalidInput("invalid namespace".into()))?,
            Some(_) => return Err(RuntimeError::InvalidInput("invalid namespace".into())),
            None => token.gate_namespace().clone(),
        };
        // A constituent of a call under a request scope names a namespace of the
        // scope's read set, as a direct call does (ADR-007).
        if let Some(request_scope) = token.request_scope() {
            if !request_scope.read().contains(&namespace) {
                return Err(RuntimeError::InvalidInput(format!(
                    "namespace {:?} is not in this call's read set",
                    namespace.as_str()
                )));
            }
        }
        // The constituent runs on the token returned below, which writes and reads
        // `namespace` alone.
        let request =
            GateRequest::new(token.actor().clone(), namespace.clone(), verb, args.clone())
                .with_scope(Some(namespace.clone()), vec![namespace.clone()]);
        self.authorize_secondary_kg_operation(token, request, Some(target_id))
            .await?;
        Ok(token
            .with_namespace(namespace.clone())
            .with_gate_namespace(namespace)
            .with_gate_explicit_namespace(
                args.get("namespace")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            )
            .with_request_id(token.request_id()))
    }

    async fn authorize_secondary_kg_operation(
        &self,
        token: &NamespaceToken,
        gate_req: GateRequest,
        effective_id: Option<uuid::Uuid>,
    ) -> Result<(), RuntimeError> {
        let verb = gate_req.verb.as_str();
        let decision = khive_gate::check_with_mailbox_policy(self.gate.as_ref(), &gate_req);
        match decision {
            Ok(decision) => {
                let audit = masked_audit_event(&gate_req, &decision, self.gate.impl_name());
                tracing::info!(
                    audit_event = %serde_json::to_string(&audit)
                        .unwrap_or_else(|_| "{\"error\":\"serialize\"}".into()),
                    effective_target_id = ?effective_id,
                    "gate.check"
                );
                let denied = matches!(&decision, GateDecision::Deny { .. });
                let receipt = if let Some(store) = &self.event_store {
                    let mut event = build_audit_storage_event(
                        &gate_req,
                        &audit,
                        if denied {
                            EventOutcome::Denied
                        } else {
                            EventOutcome::Success
                        },
                        Some(crate::cost_unit::base_resource_payload(token.request_id())),
                    );
                    if let Some(id) = effective_id {
                        event = event.with_target(id);
                    }
                    if !denied {
                        stamp_observed_bindings(
                            &mut event,
                            observe_bindings(self.gate.as_ref(), &gate_req, None).as_deref(),
                        );
                    }
                    if denied {
                        self.append_gate_denied_row(store, event, verb).await
                    } else {
                        let outcome = append_audit_event_best_effort(
                            self.audit_batch.as_ref(),
                            store,
                            event,
                            verb,
                            crate::audit_batch::AuditProducer::EffectiveTargetCheck,
                            false,
                        )
                        .await;
                        fold_audit_obligation(Ok(()), outcome, |_| Value::Null)?;
                        crate::error::DenialReceipt::no_store()
                    }
                } else {
                    crate::error::DenialReceipt::no_store()
                };
                match decision {
                    GateDecision::Allow { .. } => Ok(()),
                    GateDecision::Deny { reason } => Err(RuntimeError::PermissionDenied {
                        verb: verb.to_string(),
                        reason,
                        receipt: Box::new(receipt),
                    }),
                }
            }
            Err(error) => Err(self
                .gate_unavailable_error(&gate_req, &error, token.request_id(), effective_id)
                .await),
        }
    }

    /// Resolve a prefix across the same inventory, rejecting distinct UUIDs.
    ///
    /// Retains the local prefix scanner's entity/note/event/edge collision domain,
    /// including sidecar events. The returned UUID is not a substrate assertion:
    /// consumers must still fetch/type-check it. All backend failures propagate.
    pub async fn resolve_kg_read_prefix(
        &self,
        runtime: &KhiveRuntime,
        _token: &NamespaceToken,
        prefix: &str,
        include_deleted: bool,
    ) -> Result<Option<uuid::Uuid>, RuntimeError> {
        match &self.kg_read_resolver {
            Some(resolver) => resolver.prefix(prefix, include_deleted).await,
            None if include_deleted => {
                runtime
                    .resolve_prefix_unfiltered_including_deleted(prefix)
                    .await
            }
            None => runtime.resolve_prefix_unfiltered(prefix).await,
        }
    }

    /// This registry's construction-baked default namespace.
    ///
    /// Used as the fallback when a request carries no [`RequestIdentity`]
    /// override (ADR-096 Fork 1) and by transports that need to advertise
    /// their own resolved identity when forwarding to a warm daemon.
    pub fn default_namespace(&self) -> &str {
        &self.default_namespace
    }

    /// This registry's construction-baked actor identity label, if configured
    /// (ADR-057). `None` means dispatch mints `ActorRef::anonymous()` absent a
    /// per-request [`RequestIdentity`] override (ADR-096 Fork 1).
    pub fn actor_id(&self) -> Option<&str> {
        self.actor_id.as_deref()
    }

    /// This registry's construction-baked extra read-visibility namespaces
    /// (ADR-007 Rev 4 Rule 3b), used absent a per-request [`RequestIdentity`]
    /// override (ADR-096 Fork 1).
    pub fn visible_namespaces(&self) -> &[Namespace] {
        &self.visible_namespaces
    }

    /// This registry's construction-baked `[actor] owned_namespaces`
    /// (ADR-021 Delta 1), used absent a per-request [`RequestIdentity`]
    /// override. Declared by the caller, never inferred; read only by the
    /// `memory.apply_batch` old-row namespace check.
    pub fn owned_namespaces(&self) -> &[Namespace] {
        &self.owned_namespaces
    }

    /// Public verbs the loaded packs declare to keep the caller's default read set when a
    /// call names a namespace (ADR-007, declared verbs), sorted.
    pub fn default_read_verbs(&self) -> Vec<&'static str> {
        let mut verbs: Vec<&'static str> = self.default_read_verbs.iter().copied().collect();
        verbs.sort_unstable();
        verbs
    }

    /// This registry's configured audit `EventStore`, if any (ADR-094).
    ///
    /// Lets background tasks that hold a `VerbRegistry` but do not go through
    /// `dispatch` (e.g. the email channel poll loop) append best-effort
    /// lifecycle events to the same sink gate-check audit rows use, without
    /// threading a second `Option<Arc<dyn EventStore>>` field through every
    /// caller. `None` means either the historical tracing-only default or an
    /// intentionally read-only audit backend; callers that need to distinguish
    /// those cases use [`Self::audit_persistence_advisory`].
    pub fn event_store(&self) -> Option<Arc<dyn EventStore>> {
        self.event_store.clone()
    }

    /// Process-lifetime audit-batch health counters for this registry's
    /// ADR-133 seam, if one is configured. `None` exactly when
    /// [`Self::event_store`] is `None` — the same condition under which no
    /// batch exists to report on. The `db_diagnostics` verb feeds this into
    /// `KhiveRuntime::db_diagnostics_with_audit_metrics` so an operator can
    /// see flush failures and pure-observability degradation instead of the
    /// permanently-unavailable placeholder a bare `KhiveRuntime` reports.
    ///
    /// `admission_refused_obligations`, `retry_exhausted_obligations`,
    /// and `admission_unresolved_obligations`
    /// are sourced separately from [`audit_admission_refused_obligation_count`],
    /// [`audit_retry_exhausted_obligation_count`], and
    /// [`audit_admission_unresolved_obligation_count`] rather than from
    /// `batch.health_metrics()`: they count a decision made in
    /// `append_audit_event_best_effort` (ADR-103 Amendment 3 / ADR-133
    /// Amendment 1), not a property of the batch itself, so they are
    /// process-wide like the rest of this struct's fields rather than
    /// per-`AuditBatch`.
    pub fn audit_batch_metrics(&self) -> Option<khive_db::diagnostics::RuntimeAuditBatchMetrics> {
        self.audit_batch.as_ref().map(|batch| {
            let m = batch.health_metrics();
            khive_db::diagnostics::RuntimeAuditBatchMetrics {
                flush_failures: m.flush_failures,
                degraded_rows: m.degraded_rows,
                degraded: m.degraded,
                admission_refused_obligations: audit_admission_refused_obligation_count(),
                admission_refused_obligations_last_at_ms:
                    audit_admission_refused_obligation_last_at_ms(),
                retry_exhausted_obligations: audit_retry_exhausted_obligation_count(),
                retry_exhausted_obligations_last_at_ms: audit_retry_exhausted_obligation_last_at_ms(
                ),
                admission_unresolved_obligations: audit_admission_unresolved_obligation_count(),
                admission_unresolved_obligations_last_at_ms:
                    audit_admission_unresolved_obligation_last_at_ms(),
                audit_success_rows_omitted: self.audit_success_rows_omitted_counts(),
                audit_success_rows_sampled_out: self.audit_success_rows_sampled_out_counts(),
                audit_success_rows_forced: self.audit_success_rows_forced_counts(),
            }
        })
    }

    /// This registry's shared ADR-133 audit-batch seam. The recall handler
    /// uses this same instance for its best-effort `RecallExecuted` rows.
    /// `None` when no `EventStore` was configured (the batch is constructed
    /// from one). Admission-pressure mechanism tests also use it so they
    /// can saturate and drain the SAME instance a real dispatch uses
    /// (#2117, #2147, #2208, #2217) instead of testing a
    /// look-alike.
    pub fn audit_batch_handle(&self) -> Option<Arc<crate::audit_batch::AuditBatch>> {
        self.audit_batch.clone()
    }

    /// Stop admitting new audit rows and wait for every already-accepted row
    /// to reach a terminal state (ADR-133).
    ///
    /// A no-op returning `Ok(())` when no `EventStore` — and therefore no
    /// audit-batch seam — is configured. Callers that own this registry's
    /// shutdown sequence should call this before tearing down the writer or
    /// database so no accepted audit row is silently dropped mid-flight.
    pub async fn shutdown_audit_batch(
        &self,
    ) -> Result<(), crate::audit_batch::AuditTerminalReason> {
        use crate::audit_batch::AuditBatchControl;
        match &self.audit_batch {
            Some(audit_batch) => audit_batch.close_and_drain().await,
            None => Ok(()),
        }
    }

    /// Advisory for a dispatch whose configured audit sink is read-only.
    ///
    /// The MCP transport places this beside successful per-operation results;
    /// `None` means audit persistence is configured normally or was never
    /// configured at all.
    pub fn audit_persistence_advisory(&self) -> Option<Value> {
        self.audit_store_read_only.then(|| {
            serde_json::json!({
                "code": AUDIT_PERSISTENCE_SKIPPED_READ_ONLY,
                "severity": "warning",
                "component": "audit_event_store",
                "reason": "read_only_backend",
                "message": "operation completed, but its dispatch audit event was not persisted because the audit backend is read-only",
            })
        })
    }

    /// Explicit, fail-closed opt-in for admission-pressure audit degradation
    /// (#2147/#2217). `VerbCategory::Assertive` alone is NOT a
    /// sound proxy for "safe to drop this dispatch's own audit row under
    /// audit-lane admission pressure": several Assertive handlers have
    /// their own durable or accounting-bearing side effects. The reviewed
    /// exclusions are:
    /// - `memory.recall` dispatches `brain.record_serve` as a background
    ///   write; degrading `memory.recall`'s row raises the risk that a
    ///   serve goes unaccounted for if the ledger dispatch itself later
    ///   also races admission pressure.
    /// - `db_diagnostics` may backfill WAL frames via a PASSIVE checkpoint
    ///   probe — physical I/O, not a pure in-memory read.
    /// - `knowledge.search`, `knowledge.suggest`, and auto
    ///   `knowledge.compose` may start persistent ANN consumer/checkpoint
    ///   maintenance from their nominal read path.
    /// - `git.checkout`, `git.diff` and `git.reconcile` persist a durable
    ///   receipt on every dispatch (checkout and diff also write a manifest
    ///   or diff blob), so their accounting row is not droppable.
    /// - `tool.check` persists a policy decision receipt. `git.receipts`,
    ///   `git.gates`, `git.status`, `git.log`, `git.is_ancestor`, `git.pr_state`, `git.pr_list`, `git.issue`,
    ///   `git.issue_list`, `git.check_log`, `git.check_runs`, `git.runs`, `git.run_jobs` and
    ///   `git.job_log` dispatch that check and require the decision write. Both log downloads
    ///   (`git.check_log` and `git.job_log`) also publish a blob.
    /// - `exec.tree_diff` writes the full change list as a blob whenever its
    ///   reply cuts the list (ADR-181 Amendment 18), so a read result can
    ///   carry a required write.
    /// - `comm.withheld_body` writes an access audit event on every call;
    ///   the record of who read a withheld original is the point of the
    ///   verb, so its accounting row is never droppable.
    ///
    /// What membership here means, precisely: the verb performs no domain
    /// mutation, so its OWN per-dispatch audit/accounting row may be dropped
    /// under transient admission pressure without the caller losing a
    /// meaningful result (ADR-103 Amendment 3, ADR-133 Amendment 1). It does
    /// NOT mean the handler is free of every event-plane write: `search`
    /// still fires its own best-effort `SearchExecuted` telemetry, and
    /// `context` still records a one-time `ConfigLocked` event, both on
    /// independent code paths this mechanism never touches — those events
    /// commit or fail on their own terms, unaffected by whether this
    /// dispatch's own audit row degrades.
    ///
    /// Every entry here MUST be declared `VerbCategory::Assertive` in its
    /// named pack's live vocabulary. The
    /// `admission_degrade_safe_assertive_census_matches_live_pack_sources`
    /// test below scans every pack that currently declares public Assertive
    /// handlers and requires every such handler to be classified exactly
    /// once as safe or as a known incidental writer. A new Assertive verb
    /// therefore fails closed both at runtime and in the source census until
    /// it receives an explicit side-effect review.
    ///
    /// Entries are `(owning pack name, verb)` pairs, not bare verb names:
    /// [`Self::admission_degrade_safe`] requires the handler actually
    /// resolved for `verb` to belong to the exact pack named here. A verb
    /// name alone is not a sound key — any pack registered through the same
    /// [`PackRegistry`]/[`VerbRegistryBuilder`] path can declare a handler
    /// under any name it likes, including one that collides with a name on
    /// this list, and unique-verb-name validation only rejects that
    /// collision when the real owning pack is *also* loaded. A deployment
    /// that omits the real pack (or loads a third-party pack instead) would
    /// let a same-named write-performing handler inherit degrade-safety it
    /// never earned. Binding to the pack closes that gap.
    pub(super) const ADMISSION_DEGRADE_SAFE_VERBS: &'static [(&'static str, &'static str)] = &[
        // agent
        ("agent", "agent.observe"),
        // exec (reads of the blob store, the run receipt and event tables, or
        // the resolved configuration; the writers are exec.tree and
        // exec.tree_put, Declarations, and exec.run, a Directive; exec.tree_diff
        // writes a change-list blob when it cuts the list, so it is not here)
        ("exec", "exec.tree_get"),
        ("exec", "exec.receipt"),
        ("exec", "exec.runs"),
        ("exec", "exec.events"),
        ("exec", "exec.identity"),
        // git
        // Canonical get project check plus bounded cursor SELECT; no domain writes.
        ("git", "git.ingest_cursor"),
        // blob
        ("blob", "blob.get"),
        ("blob", "blob.stat"),
        // brain
        ("brain", "brain.event_counts"),
        ("brain", "brain.event_page"),
        ("brain", "brain.profiles"),
        ("brain", "brain.profile"),
        ("brain", "brain.resolve"),
        ("brain", "brain.bindings"),
        // charter (SQL reader only; compile reads the phrase registry and
        // writes nothing, the other writers are Declarations and Directives)
        ("charter", "charter.compile"),
        ("charter", "charter.get"),
        ("charter", "charter.list"),
        ("charter", "charter.runs"),
        ("charter", "charter.waiting"),
        // forms (graph reads only; the five writers commit one changeset each)
        ("forms", "forms.fields"),
        ("forms", "forms.resolve"),
        ("forms", "forms.neighbourhood"),
        ("forms", "forms.check"),
        ("forms", "forms.lint"),
        ("forms", "forms.export"),
        ("forms", "forms.terms"),
        ("forms", "forms.subjects"),
        // operation (SQL reader, kg event and list reads and forms reads only; the writers
        // commit one atomic unit each)
        ("operation", "operation.frontier"),
        ("operation", "operation.check"),
        ("operation", "operation.resolve"),
        ("operation", "operation.export_records"),
        ("operation", "operation.trace"),
        ("operation", "operation.traces"),
        ("operation", "operation.list"),
        ("operation", "operation.get"),
        ("operation", "operation.contract"),
        ("operation", "operation.conform"),
        ("operation", "operation.facts"),
        // projects (reads of the server's project directory and counts over
        // each project store; no writes)
        ("projects", "projects.list"),
        ("projects", "projects.describe"),
        // Registered rollback-mode map reads: no domain or maintenance writes.
        ("code", "code.deps"),
        ("code", "code.list"),
        ("code", "code.search"),
        // Registered-map analysis: one read transaction on a registered rollback-mode
        // map; no domain, maintenance or event writes.
        ("code", "code.coupling"),
        ("code", "code.health"),
        ("code", "code.cycles"),
        // comm
        ("comm", "comm.delivered"),
        ("comm", "comm.transport_status"),
        ("comm", "comm.inbox"),
        ("comm", "comm.unread"),
        ("comm", "comm.thread"),
        ("comm", "comm.health"),
        ("comm", "comm.probe"),
        // gtd
        ("gtd", "gtd.census"),
        ("gtd", "gtd.counts"),
        ("gtd", "gtd.next"),
        ("gtd", "gtd.tasks"),
        // kg
        ("kg", "get"),
        ("kg", "list"),
        ("kg", "stats"),
        ("kg", "count"),
        ("kg", "search"),
        ("kg", "neighbors"),
        ("kg", "traverse"),
        ("kg", "context"),
        ("kg", "query"),
        ("kg", "resolve"),
        ("kg", "whoami"),
        // schema reports the loaded vocabulary and the declared endpoint
        // matrix from the registry's in-memory declarations: no store read,
        // no store write, no event.
        ("kg", "schema"),
        // scan runs the secret gate over caller-supplied text in process: no
        // store read, no store write, no event.
        ("kg", "scan"),
        ("kg", "verbs"),
        ("kg", "stream.read"),
        ("kg", "stream.stat"),
        // knowledge (ANN-maintaining search/suggest/compose are excluded)
        ("knowledge", "knowledge.get"),
        ("knowledge", "knowledge.list"),
        ("knowledge", "knowledge.export"),
        ("knowledge", "knowledge.stats"),
        ("knowledge", "knowledge.fold"),
        ("knowledge", "knowledge.topic"),
        // moodboard
        ("moodboard", "moodboard.model"),
        ("moodboard", "moodboard.search"),
        ("moodboard", "moodboard.preference"),
        // schedule
        ("schedule", "schedule.agenda"),
        // session
        ("session", "session.list"),
        ("session", "session.resume"),
        ("session", "session.export"),
        ("session", "session.search"),
        // Fixed SQL reads and file metadata only; no domain or maintenance write.
        ("session", "session.stats"),
        // tool (registry, grant and policy reads; tool.suggest runs the same
        // hybrid search as the kg search and context verbs above)
        ("tool", "tool.suggest"),
        ("tool", "tool.describe"),
        ("tool", "tool.read"),
        ("tool", "tool.list"),
        ("tool", "tool.requests"),
        ("tool", "tool.policies"),
    ];

    /// Sorted copy of [`Self::ADMISSION_DEGRADE_SAFE_VERBS`], built once, so
    /// [`VerbRegistryBuilder::build`] can decide each trusted handler's
    /// eligibility with a binary search instead of a linear scan over every
    /// entry. Consulted exactly once per registry, at `build()` time — see
    /// [`Self::admission_degrade_safe`] for why no per-dispatch scan exists
    /// anymore. The source list above stays grouped by pack (with a `//
    /// <pack>` comment per group) for human review; this is a derived,
    /// lookup-shaped view of the same data, not a second source of truth.
    pub(super) fn admission_degrade_safe_sorted() -> &'static [(&'static str, &'static str)] {
        static SORTED: std::sync::LazyLock<Vec<(&'static str, &'static str)>> =
            std::sync::LazyLock::new(|| {
                let mut pairs = VerbRegistry::ADMISSION_DEGRADE_SAFE_VERBS.to_vec();
                pairs.sort_unstable();
                pairs
            });
        &SORTED
    }

    /// Whether `verb` is both declared [`VerbCategory::Assertive`] (the
    /// speech-act tag for handlers that "retrieve and present facts" rather
    /// than committing a domain change) AND explicitly opted in to
    /// admission-pressure audit degradation via
    /// [`Self::ADMISSION_DEGRADE_SAFE_VERBS`] under the exact pack that
    /// registered it, AND declared by a pack the composition root actually
    /// vouches for (see [`VerbRegistryBuilder::register_boxed`]'s doc).
    /// Unknown, non-opted-in, wrong-pack, or untrusted-pack verbs are
    /// conservatively `false` — fail-closed, so a new Assertive handler (or
    /// one registered by a pack other than the one the allowlist names, or
    /// one registered through [`VerbRegistryBuilder::register`] rather than
    /// the trusted path) hard-fails its audit obligation like any write
    /// until someone deliberately reviews it and adds it to the allowlist.
    ///
    /// `pack.name()` is a value the `PackRuntime` trait object reports about
    /// itself — any pack registered through the public
    /// [`VerbRegistryBuilder::register`] path can claim any name, including
    /// one on the allowlist, whether or not the pack that name actually
    /// belongs to is also loaded (verb names are unique per registry, so an
    /// impostor's same-named handler is only reachable when the real pack
    /// is absent). Binding eligibility to registration-time trust — decided
    /// by the *caller*, never by the pack instance — is why this checks
    /// `degrade_safe_verbs` rather than resolving `pack.name()` at query
    /// time; [`VerbRegistryBuilder::build`] already excluded every untrusted
    /// pack's handlers from that set.
    ///
    /// The whole decision is precomputed once in `VerbRegistryBuilder::build`
    /// into [`VerbRegistry::degrade_safe_verbs`] — a verb name is unique
    /// across `Visibility::Verb` handlers within one registry
    /// (`validate_unique_verb_names`), so this is a single hash-set lookup,
    /// not a per-dispatch scan over every registered pack's handler list.
    ///
    /// Used only to decide whether a dispatch's own audit-obligation row may
    /// degrade to best-effort on transient audit-lane admission pressure
    /// (`append_audit_event_best_effort`) — a read that performed no domain
    /// write must not fail the caller just because the audit lane is
    /// momentarily saturated. Never used for permission checking, transport
    /// routing, or return-shape selection.
    pub(super) fn admission_degrade_safe(&self, verb: &str) -> bool {
        self.degrade_safe_verbs.contains(verb)
    }

    /// Transport replay eligibility from the shared operation-effects table,
    /// restricted to trusted canonical public handlers. A read that persists a
    /// fresh serve or telemetry row is excluded because the request id is
    /// correlation, not deduplication.
    /// Custom and mounted handlers cannot inherit safety from a name/category.
    pub fn is_read_replay_safe(&self, verb: &str) -> bool {
        self.read_replay_safe_verbs.contains(verb)
    }

    /// White-box accessor for [`Self::admission_degrade_safe`], needed
    /// because the admission-pressure regression tests in
    /// `tests/read_verb_admission_exhaustion.rs` compile as a separate
    /// external binary and cannot reach a crate-private method directly —
    /// the same reason [`audit_admission_refused_obligation_count`] and
    /// `AuditBatch::test_snapshot` are `pub` rather than `pub(crate)`.
    #[cfg(any(test, feature = "test-internals"))]
    pub fn admission_degrade_safe_probe(&self, verb: &str) -> bool {
        self.admission_degrade_safe(verb)
    }
}
