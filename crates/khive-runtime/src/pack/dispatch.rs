use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use khive_gate::{AuditEvent, GateDecision, GateRequest};
use khive_storage::{Event, EventStore, EventView, SubstrateKind};
use khive_types::{EventKind, EventOutcome, Namespace, Visibility};
use serde_json::Value;

use crate::error::{AuditObligationFailure, DispatchError, RuntimeError};
use crate::gtd_audit::{
    capture_dispatch_evidence, is_gtd_write_verb, GtdDispatchCapture, DIAGNOSTIC_KEY,
};
use crate::runtime::NamespaceToken;

use super::audit::{
    enrich_brain_feedback_batch_success, enrich_search_success, enrich_stream_truncate_success,
    enrich_update_record_success, stamp_client_cwd, stamp_error_class, stamp_handler_error,
};
use super::request_identity::edge_endpoint_table;
#[cfg(doc)]
use super::IdResolutionMode;
use super::{
    append_audit_event_best_effort, fold_audit_obligation, identifier_resolution_help_for,
    link_audit_success_from_result, masked_audit_event, observe_bindings,
    persist_git_digest_receipt, resolution_mode_contract, resolve_explicit_namespace,
    stamp_observed_bindings, CallScope, GitDigestReceiptOutcome, InterceptedDispatchResult,
    RequestIdentity, RequestScope, VerbRegistry, VerifiedActor,
};

impl VerbRegistry {
    /// Return the help schema envelope for a verb.
    ///
    /// Walks registered packs for the first matching `HandlerDef` and returns a
    /// structured JSON envelope. Subhandlers carry `callable_via_mcp: false`.
    /// Every envelope carries the shared `identifier_resolution` contract,
    /// listing under `resolution_modes` the modes this verb's parameters use.
    /// `link`'s envelope additionally carries `endpoint_rules` — the composed
    /// per-relation source/target allowlist (issue #964) — so batch callers can
    /// defer to the kernel's own table instead of re-implementing it locally.
    /// Every `uuid`/`array of uuid` parameter description has its
    /// declared [`IdResolutionMode`]'s contract text appended — the same
    /// text rendered under `identifier_resolution.resolution_modes` — so the
    /// full-UUID-vs-short-prefix rule is stated once per mode (in
    /// `resolution_mode_contract`) and inherited by every matching param,
    /// instead of restating it per param across every `HandlerDef` in every
    /// pack. Parameters whose mode is [`IdResolutionMode::NotApplicable`]
    /// (every non-identifier parameter) are left unchanged.
    /// Unknown or disabled verbs return `RuntimeError::UnknownVerb`. Full shape documented
    /// in `docs/protocol.md` §Request Schema.
    pub fn describe_verb(&self, verb: &str) -> Result<Value, RuntimeError> {
        if self.is_verb_disabled(verb) {
            return Err(self.unknown_verb_error(verb));
        }
        for pack in self.packs.iter() {
            for handler in pack.handlers().iter() {
                if handler.name == verb {
                    let category = format!("{:?}", handler.category);
                    let params_arr: Vec<Value> = handler
                        .params
                        .iter()
                        .map(|p| {
                            let description = match resolution_mode_contract(p.resolution_mode) {
                                Some(contract) => format!("{} {}", p.description, contract),
                                None => p.description.to_string(),
                            };
                            serde_json::json!({
                                "name": p.name,
                                "type": p.param_type,
                                "required": p.required,
                                "description": description,
                            })
                        })
                        .collect();
                    let used_modes: Vec<_> =
                        handler.params.iter().map(|p| p.resolution_mode).collect();
                    let identifier_resolution = identifier_resolution_help_for(&used_modes);
                    // Subhandlers are not callable via the MCP request surface;
                    // the help payload must match the behaviour the dispatch
                    // path enforces so callers reading `help=true` before
                    // probing see accurate availability.
                    if matches!(handler.visibility, Visibility::Subhandler) {
                        return Ok(serde_json::json!({
                            "verb": verb,
                            "pack": pack.name(),
                            "description": handler.description,
                            "category": category,
                            "params": params_arr,
                            "identifier_resolution": identifier_resolution,
                            "visibility": "internal",
                            "callable_via_mcp": false,
                            "note": "This is an internal subhandler. Calling it via the MCP \
                                     request surface returns permission denied. It can only be \
                                     invoked by internal runtime callers.",
                        }));
                    }
                    let mut envelope = serde_json::json!({
                        "verb": verb,
                        "pack": pack.name(),
                        "description": handler.description,
                        "category": category,
                        "params": params_arr,
                        "identifier_resolution": identifier_resolution,
                    });
                    // A pack that authored its own schema keeps it; every other
                    // verb gets one derived from the declarations the runtime
                    // already holds, so a bridged model has a schema to read
                    // instead of parsing the prose `params[].type`.
                    if let Some(schema) = pack.input_schema(verb) {
                        envelope["input_schema"] = schema;
                    } else {
                        let described: Vec<(String, String)> = params_arr
                            .iter()
                            .map(|p| {
                                (
                                    p["name"].as_str().unwrap_or_default().to_string(),
                                    p["description"].as_str().unwrap_or_default().to_string(),
                                )
                            })
                            .collect();
                        if let Some(schema) =
                            crate::input_schema::derive_input_schema(handler.params, &described)
                        {
                            envelope["input_schema"] = schema;
                        }
                    }
                    if self.default_read_verbs.contains(verb) {
                        envelope["reads_default_set"] = Value::Bool(true);
                    }
                    if verb == "link" {
                        envelope["endpoint_rules"] = Value::Array(edge_endpoint_table(&self.packs));
                    }
                    return Ok(envelope);
                }
            }
        }
        // Verb-visibility handler names, precomputed at build() time (internal
        // subhandlers are excluded so they are not advertised in the
        // unknown-verb error).
        Err(self.unknown_verb_error(verb))
    }

    /// Check whether the gate permits writes into `ns`.
    ///
    /// Performs a gate evaluation with verb `"authorize"` before any background
    /// loop is spawned (ADR-056 §6).  Returns `Ok(())` when the gate allows the
    /// namespace, or `Err(RuntimeError::PermissionDenied{..})` when denied.
    /// Gate errors (implementation failures) are surfaced as
    /// `RuntimeError::Internal` carrying the stable classified reason; the
    /// bounded, masked backend detail goes to the server-side log here, since
    /// callers log the returned error.
    pub fn authorize_namespace(&self, ns: Namespace) -> Result<(), RuntimeError> {
        let actor = crate::actor_identity::resolve_actor(self.actor_id.as_deref());
        // A namespace authorized for writes is also read (ADR-007).
        let req = GateRequest::new(actor, ns.clone(), "authorize", serde_json::Value::Null)
            .with_scope(Some(ns.clone()), vec![ns]);
        match self.gate.check(&req) {
            Ok(decision) if decision.is_allow() => Ok(()),
            Ok(GateDecision::Deny { reason }) => {
                Err(RuntimeError::permission_denied("authorize", reason))
            }
            Ok(_) => Err(RuntimeError::permission_denied("authorize", "gate denied")),
            Err(e) => {
                tracing::warn!(
                    error = %crate::secret_gate::bounded_masked_log_text(&e.to_string()),
                    "authorize_namespace: gate check failed (fail-closed)"
                );
                Err(RuntimeError::Internal(format!(
                    "gate error: {}",
                    e.wire_reason()
                )))
            }
        }
    }

    /// Gate and execute an operation handled outside normal pack dispatch.
    ///
    /// Multi-backend transports use this to route an operation through a
    /// coordinator while retaining [`Self::dispatch_with_identity`]'s gate and
    /// audit lifecycle. Deny is authoritative, gate errors fail closed, and an
    /// allowed audit is persisted after the intercepted operation resolves so
    /// its outcome and duration reflect the operation result. Successful
    /// `git.digest` interception uses the same strict durable-receipt exception
    /// as normal pack dispatch.
    pub async fn dispatch_intercepted_with_identity<F, Fut>(
        &self,
        verb: &str,
        params: &Value,
        identity: Option<&RequestIdentity>,
        dispatch: F,
    ) -> Result<Value, RuntimeError>
    where
        F: FnOnce(Namespace) -> Fut,
        Fut: std::future::Future<Output = Result<Value, RuntimeError>>,
    {
        self.dispatch_intercepted_with_metadata_with_identity(
            verb,
            params,
            identity,
            |namespace| async move {
                dispatch(namespace)
                    .await
                    .map(|result| InterceptedDispatchResult::new(result, ()))
            },
        )
        .await
        .map(|outcome| outcome.result)
    }

    /// Gate and execute an intercepted operation whose transport needs typed
    /// metadata in addition to the canonical verb result.
    ///
    /// Audit accounting always receives `outcome.result`; `outcome.metadata`
    /// crosses the dispatch seam unchanged for the transport to place beside
    /// that result in its own envelope.
    pub async fn dispatch_intercepted_with_metadata_with_identity<M, F, Fut>(
        &self,
        verb: &str,
        params: &Value,
        identity: Option<&RequestIdentity>,
        dispatch: F,
    ) -> Result<InterceptedDispatchResult<M>, RuntimeError>
    where
        F: FnOnce(Namespace) -> Fut,
        Fut: std::future::Future<Output = Result<InterceptedDispatchResult<M>, RuntimeError>>,
    {
        self.dispatch_intercepted_with_metadata_and_disposition(verb, params, identity, dispatch)
            .await
            .map_err(DispatchError::into_source)
    }

    /// Append the `GateDenied` row of a refused dispatch and report what the
    /// caller may cite: the row's id when it committed, otherwise why not.
    pub(super) async fn append_gate_denied_row(
        &self,
        store: &Arc<dyn EventStore>,
        event: Event,
        verb: &str,
    ) -> crate::error::DenialReceipt {
        let audit_event_id = event.id;
        match append_audit_event_best_effort(
            self.audit_batch.as_ref(),
            store,
            event,
            verb,
            crate::audit_batch::AuditProducer::GateDenied,
            false,
        )
        .await
        {
            Ok(()) => crate::error::DenialReceipt {
                audit_event_id: Some(audit_event_id),
                audit_outcome: crate::error::DenialAuditOutcome::Committed,
            },
            Err(failure) => crate::error::DenialReceipt {
                audit_event_id: None,
                audit_outcome: crate::error::DenialAuditOutcome::NotCommitted(failure.wire_code()),
            },
        }
    }

    /// Execute an intercepted operation while retaining this boundary's failure provenance.
    /// Successful canonical results and typed metadata are returned unchanged.
    pub async fn dispatch_intercepted_with_metadata_and_disposition<M, F, Fut>(
        &self,
        verb: &str,
        params: &Value,
        identity: Option<&RequestIdentity>,
        dispatch: F,
    ) -> Result<InterceptedDispatchResult<M>, DispatchError>
    where
        F: FnOnce(Namespace) -> Fut,
        Fut: std::future::Future<Output = Result<InterceptedDispatchResult<M>, RuntimeError>>,
    {
        self.dispatch_intercepted_with_token_and_disposition(verb, params, identity, |token| {
            dispatch(token.gate_namespace().clone())
        })
        .await
    }

    /// Intercept an operation with the sealed caller token, minted before the
    /// gate decision so the Gate request carries its scope, and handed to
    /// `dispatch` only once the gate admits the call. Coordinated reads retain the resolved actor and their
    /// existing namespace selection without reconstructing identity from args.
    pub async fn dispatch_intercepted_with_token_and_disposition<M, F, Fut>(
        &self,
        verb: &str,
        params: &Value,
        identity: Option<&RequestIdentity>,
        dispatch: F,
    ) -> Result<InterceptedDispatchResult<M>, DispatchError>
    where
        F: FnOnce(NamespaceToken) -> Fut,
        Fut: std::future::Future<Output = Result<InterceptedDispatchResult<M>, RuntimeError>>,
    {
        // The served-verb check of `dispatch_with_authority`, on the intercepted path too.
        let binding = self.binding_for_verb(verb);
        if let Some(binding) = binding {
            if !binding.serves(verb) {
                return Err(DispatchError::before_dispatch(
                    RuntimeError::BackendUnserved {
                        backend: binding.backend().to_owned(),
                        verb: verb.to_owned(),
                    },
                ));
            }
        }
        if self.is_verb_disabled(verb) {
            // Use the ordinary unknown-verb path, including attribution and audit,
            // without invoking an interceptor that could perform the mutation.
            self.dispatch_with_disposition(verb, params.clone(), identity.cloned())
                .await?;
            return Err(DispatchError::before_dispatch(
                self.unknown_verb_error(verb),
            ));
        }
        let request_id = identity.and_then(|id| id.request_id);
        let gate_req = self
            .gate_request_with_identity(verb, params, identity)
            .map_err(DispatchError::before_dispatch)?;
        // The token is minted before the check so the Gate request carries its scope.
        let token = self
            .mint_intercepted_read_token(&gate_req, params, identity)
            .map_err(DispatchError::before_dispatch)?;
        let gate_req = self.scope_for_call(gate_req, verb, params, &token);
        let gate_decision = khive_gate::check_with_mailbox_policy(self.gate.as_ref(), &gate_req);
        let mut deferred_audit = match gate_decision {
            Ok(decision) => {
                let audit = masked_audit_event(&gate_req, &decision, self.gate.impl_name());
                tracing::info!(
                    audit_event = %serde_json::to_string(&audit)
                        .unwrap_or_else(|_| "{\"error\":\"serialize\"}".into()),
                    "gate.check"
                );
                if let GateDecision::Deny { reason } = decision {
                    let receipt = match &self.event_store {
                        Some(store) => {
                            let event = self.build_dispatch_audit_event(
                                &gate_req,
                                &audit,
                                EventOutcome::Denied,
                                Some(crate::cost_unit::base_resource_payload(request_id)),
                            );
                            // The dispatch returns `PermissionDenied` below
                            // whether or not this row commits — a deny never
                            // reports success — so a commit failure has no
                            // caller-visible outcome to fold into; the receipt
                            // on the refusal says whether the row the caller
                            // could cite exists.
                            self.append_gate_denied_row(store, event, verb).await
                        }
                        None => crate::error::DenialReceipt::no_store(),
                    };
                    return Err(DispatchError::before_dispatch(
                        RuntimeError::PermissionDenied {
                            verb: verb.to_string(),
                            reason,
                            receipt: Box::new(receipt),
                        },
                    ));
                }
                Some(audit)
            }
            Err(err) => {
                return Err(DispatchError::before_dispatch(
                    self.gate_unavailable_error(&gate_req, &err, request_id, None)
                        .await,
                ));
            }
        };

        let started = Instant::now();
        let (mut result, search_arms) = crate::search_audit::capture(verb == "search", async {
            Self::bound_handler(binding, verb, dispatch(token)).await
        })
        .await;
        let domain_succeeded = result.is_ok();
        let duration_us = started.elapsed().as_micros() as i64;
        let receipt_outcome = if verb == "git.digest" && result.is_ok() {
            let resource = result.as_ref().ok().map(|outcome| {
                crate::cost_unit::resource_payload(
                    verb,
                    &gate_req.args,
                    &outcome.result,
                    || 0,
                    request_id,
                )
            });
            // The receipt helper operates on the canonical verb result. Move
            // that value out temporarily so it can turn receipt failures into
            // the outer dispatch error without discarding successful typed
            // transport metadata.
            let mut receipt_result: Result<Value, RuntimeError> = match result.as_mut() {
                Ok(outcome) => Ok(std::mem::take(&mut outcome.result)),
                Err(_) => unreachable!("git.digest receipt path is guarded by result.is_ok()"),
            };
            let outcome = persist_git_digest_receipt(
                self.event_store.as_ref(),
                self.audit_batch.as_ref(),
                self.gate.as_ref(),
                &gate_req,
                deferred_audit.as_ref(),
                &mut receipt_result,
                duration_us,
                resource,
            )
            .await;
            match receipt_result {
                Ok(receipted_result) => {
                    if let Ok(intercepted) = &mut result {
                        intercepted.result = receipted_result;
                    }
                }
                Err(error) => result = Err(error),
            }
            Some(outcome)
        } else {
            None
        };
        if receipt_outcome.is_none()
            || receipt_outcome == Some(GitDigestReceiptOutcome::BuildRejected)
        {
            if let Some(audit) = deferred_audit.take() {
                let audit_outcome = self
                    .persist_intercepted_audit(
                        &gate_req,
                        audit,
                        result.as_ref().map(|outcome| &outcome.result),
                        duration_us,
                        request_id,
                        search_arms,
                    )
                    .await;
                result = fold_audit_obligation(result, audit_outcome, |outcome| outcome.result);
            }
        }
        result.map_err(|error| DispatchError::after_handler(error, domain_succeeded))
    }

    async fn persist_intercepted_audit(
        &self,
        gate_req: &GateRequest,
        audit: AuditEvent,
        result: Result<&Value, &RuntimeError>,
        duration_us: i64,
        request_id: Option<u64>,
        search_arms: crate::search_audit::SearchArms,
    ) -> Result<(), AuditObligationFailure> {
        let verb = gate_req.verb.as_str();
        let Some(store) = &self.event_store else {
            return Ok(());
        };
        let observed = observe_bindings(self.gate.as_ref(), gate_req, result.ok());
        let success_row =
            self.audit_success_row_action_observed(verb, result.ok(), observed.is_some());
        if success_row.is_skipped() {
            return Ok(());
        }
        let mut event = match result {
            Ok(value) if verb == "link" && gate_req.args.get("links").is_none() => {
                let resource = crate::cost_unit::resource_payload(
                    verb,
                    &gate_req.args,
                    value,
                    || 0,
                    request_id,
                );
                match link_audit_success_from_result(audit.clone(), value) {
                    Some((edge_id, mut payload)) => {
                        if let Value::Object(ref mut map) = payload {
                            map.insert("resource".to_string(), resource);
                        }
                        let mut event = Event::new(
                            gate_req.namespace.as_str(),
                            gate_req.verb.as_str(),
                            EventKind::Audit,
                            SubstrateKind::Event,
                            format!("{}:{}", gate_req.actor.kind, gate_req.actor.id),
                        )
                        .with_outcome(EventOutcome::Success)
                        .with_target(edge_id)
                        .with_payload(payload)
                        .with_payload_schema_version(2)
                        .with_duration_us(duration_us);
                        stamp_client_cwd(&mut event, gate_req);
                        event
                    }
                    None => self
                        .build_dispatch_audit_event(
                            gate_req,
                            &audit,
                            EventOutcome::Success,
                            Some(resource),
                        )
                        .with_duration_us(duration_us),
                }
            }
            Ok(value) => self
                .build_dispatch_audit_event(
                    gate_req,
                    &audit,
                    EventOutcome::Success,
                    Some(success_row.resource(crate::cost_unit::resource_payload(
                        verb,
                        &gate_req.args,
                        value,
                        || 0,
                        request_id,
                    ))),
                )
                .with_duration_us(duration_us),
            Err(_) => self
                .build_dispatch_audit_event(
                    gate_req,
                    &audit,
                    EventOutcome::Error,
                    Some(crate::cost_unit::base_resource_payload(request_id)),
                )
                .with_duration_us(duration_us),
        };
        match result {
            Ok(value) => {
                self.enrich_audit_subject_success(&mut event, verb, value);
                enrich_stream_truncate_success(&mut event, gate_req, value);
                enrich_search_success(&mut event, gate_req, value, search_arms);
                enrich_update_record_success(&mut event, gate_req, value);
            }
            Err(error) => stamp_handler_error(&mut event, error),
        }
        stamp_observed_bindings(&mut event, observed.as_deref());
        let producer = if result.is_ok() {
            crate::audit_batch::AuditProducer::DispatchSucceeded
        } else {
            crate::audit_batch::AuditProducer::DispatchFailed
        };
        append_audit_event_best_effort(
            self.audit_batch.as_ref(),
            store,
            event,
            verb,
            producer,
            self.admission_degrade_safe(verb),
        )
        .await
    }

    /// A create refusal may reveal its key holder only when the same caller can list it.
    pub fn allows_note_key_disclosure(
        &self,
        token: &NamespaceToken,
        kind: &str,
        key: &str,
    ) -> bool {
        let request = token.scope_gate_request(GateRequest::new(
            token.actor().clone(),
            token.namespace().clone(),
            "list",
            serde_json::json!({"kind":"note", "note_kind":kind, "key_prefix":key}),
        ));
        self.gate
            .check(&request)
            .is_ok_and(|decision| decision.is_allow())
    }

    /// A keyed entity create may reveal the key's holder only when the same
    /// caller can list entities of that kind (ADR-221 section 1).
    pub fn allows_entity_key_disclosure(&self, token: &NamespaceToken, kind: &str) -> bool {
        let request = token.scope_gate_request(GateRequest::new(
            token.actor().clone(),
            token.namespace().clone(),
            "list",
            serde_json::json!({"kind": kind}),
        ));
        self.gate
            .check(&request)
            .is_ok_and(|decision| decision.is_allow())
    }

    /// The caller's declared owned namespaces for one dispatch: the per-request
    /// identity's list when an identity is supplied, else the registry's baked
    /// list. Entries that fail `Namespace::parse` are dropped, so a malformed
    /// declaration can only shrink what the caller owns, never widen it.
    fn owned_namespaces_for(&self, identity: Option<&RequestIdentity>) -> Vec<Namespace> {
        match identity {
            Some(identity) => identity
                .owned_namespaces
                .iter()
                .filter_map(|namespace| Namespace::parse(namespace).ok())
                .collect(),
            None => self.owned_namespaces.clone(),
        }
    }

    fn mint_intercepted_read_token(
        &self,
        gate_req: &GateRequest,
        params: &Value,
        identity: Option<&RequestIdentity>,
    ) -> Result<NamespaceToken, RuntimeError> {
        let request_scope = identity.and_then(RequestIdentity::request_scope);
        // Preserve the coordinator's existing namespace selection: the gate
        // namespace is primary, and explicit namespace input stays narrow.
        let visible = if params.get("namespace").is_some() {
            Vec::new()
        } else if let Some(request_scope) = request_scope {
            // A request scope's read set is exact (ADR-007): no `local` beside it.
            request_scope.read().to_vec()
        } else {
            let mut visible = match identity {
                Some(identity) => identity.parsed_visible_namespaces()?,
                None => self.visible_namespaces.clone(),
            };
            visible.push(Namespace::local());
            visible
        };
        let token = NamespaceToken::mint_with_visibility(
            gate_req.namespace.clone(),
            visible,
            gate_req.actor.clone(),
        )
        .with_gate_namespace(gate_req.namespace.clone())
        .with_gate_explicit_namespace(
            params
                .get("namespace")
                .and_then(Value::as_str)
                .map(str::to_owned),
        )
        .with_request_id(identity.and_then(|identity| identity.request_id))
        .with_owned_namespaces(match request_scope {
            Some(request_scope) => request_scope.owned().to_vec(),
            None => self.owned_namespaces_for(identity),
        })
        .with_process_ref(match identity {
            Some(identity) => identity.process_ref.clone(),
            None => crate::config::process_ref_from_env(),
        })
        .with_request_scope(request_scope.cloned());
        Ok(match request_scope {
            Some(request_scope) => token.with_default_visible(request_scope.read().to_vec()),
            None => token,
        })
    }

    /// `gate_req` with the scope of a call made with `token` (ADR-007): the namespace
    /// it writes, as the pack owning `verb` reports it or else the token's own, and
    /// the token's visible set, or the caller's whole read set when the owning pack
    /// reports that the call reads its default read set too. A call under a request
    /// scope reads that scope's read set, whichever namespace it names.
    fn scope_for_call(
        &self,
        gate_req: GateRequest,
        verb: &str,
        params: &Value,
        token: &NamespaceToken,
    ) -> GateRequest {
        let pack = self
            .packs
            .iter()
            .find(|pack| pack.handlers().iter().any(|handler| handler.name == verb));
        let write_namespace = pack
            .and_then(|pack| pack.write_namespace(verb, params, token))
            .unwrap_or_else(|| token.namespace().clone());
        let read_set = if let Some(request_scope) = token.request_scope() {
            request_scope.read().to_vec()
        } else if pack.is_some_and(|pack| pack.reads_default_read_set(verb, params)) {
            token.caller_read_set()
        } else {
            token.visible_namespaces().to_vec()
        };
        gate_req.with_scope(Some(write_namespace), read_set)
    }

    fn gate_request_with_identity(
        &self,
        verb: &str,
        params: &Value,
        identity: Option<&RequestIdentity>,
    ) -> Result<GateRequest, RuntimeError> {
        if let Some(identity) = identity {
            identity.parsed_visible_namespaces()?;
        }
        let default_namespace = identity
            .map(|id| id.namespace.as_str())
            .unwrap_or(self.default_namespace.as_str());
        let namespace = resolve_explicit_namespace(params, default_namespace)?;
        // A call under a request scope reads and writes only namespaces of the
        // scope's read set (ADR-007): one outside it is refused before the Gate,
        // and nothing is read or written.
        if let Some(request_scope) = identity.and_then(RequestIdentity::request_scope) {
            if !request_scope.read().contains(&namespace) {
                return Err(RuntimeError::InvalidInput(format!(
                    "namespace {:?} is not in this call's read set",
                    namespace.as_str()
                )));
            }
        }
        let actor_id = identity
            .map(|id| id.actor_id.as_deref())
            .unwrap_or(self.actor_id.as_deref());
        let actor = crate::actor_identity::resolve_actor(actor_id);
        // GateRequest.args deliberately captures submitted dispatch arguments.
        // The handler's canonicalization and kind hooks have not run; a policy
        // requiring their effective values belongs after that handler work.
        let req = GateRequest::new(actor, namespace, verb, params.clone());
        crate::mailbox_view::validate_mailbox_request(&req)?;
        Ok(req)
    }

    pub(super) async fn gate_unavailable_error(
        &self,
        gate_req: &GateRequest,
        error: &khive_gate::GateError,
        request_id: Option<u64>,
        effective_target: Option<uuid::Uuid>,
    ) -> RuntimeError {
        let audit = AuditEvent::gate_unavailable(gate_req, self.gate.impl_name())
            .with_operation_attribution(
                khive_storage::operation_context::current_operation_attribution(),
            );
        tracing::info!(
            audit_event = %serde_json::to_string(&audit)
                .unwrap_or_else(|_| "{\"error\":\"serialize\"}".into()),
            "gate.check"
        );
        tracing::warn!(
            verb = %gate_req.verb,
            error = %crate::secret_gate::bounded_masked_log_text(&error.to_string()),
            "gate check failed (fail-closed)"
        );
        let failure = RuntimeError::GateUnavailable {
            verb: gate_req.verb.clone(),
            // Caller-visible: a stable, classified reason derived from the
            // `GateError` variant only. `error`'s `Display` text is logged
            // above (server-side, via `tracing::warn!`) and must never be
            // interpolated here — a gate backend's error message can embed
            // connection details, addresses, or credentials.
            reason: error.wire_reason().to_string(),
        };
        if let Some(store) = &self.event_store {
            let mut event = self.build_dispatch_audit_event(
                gate_req,
                &audit,
                EventOutcome::Error,
                Some(crate::cost_unit::base_resource_payload(request_id)),
            );
            stamp_error_class(&mut event, failure.audit_error_class());
            if let Some(target) = effective_target {
                event = event.with_target(target);
            }
            let _ = append_audit_event_best_effort(
                self.audit_batch.as_ref(),
                store,
                event,
                gate_req.verb.as_str(),
                crate::audit_batch::AuditProducer::GateUnavailable,
                false,
            )
            .await;
        }
        failure
    }

    /// Dispatch a verb to the first pack that handles it.
    ///
    /// Routes through the gate, then invokes the matching pack handler. When
    /// `params["help"] == true`, short-circuits to `describe_verb` with no side effects.
    /// Gate errors fail closed. Full dispatch flow documented in `docs/protocol.md`.
    ///
    /// Equivalent to `self.dispatch_with_identity(verb, params, None)` — uses
    /// this registry's construction-baked `default_namespace` / `actor_id` /
    /// `visible_namespaces`.
    pub async fn dispatch(&self, verb: &str, params: Value) -> Result<Value, RuntimeError> {
        self.dispatch_with_identity(verb, params, None).await
    }

    /// Dispatch a verb, optionally overriding this registry's baked identity
    /// scalars for exactly this call (ADR-096 Fork 1).
    ///
    /// `identity = None` behaves exactly like [`Self::dispatch`]. `identity =
    /// Some(id)` uses `id.namespace` / `id.actor_id` / `id.visible_namespaces`
    /// in place of `self.default_namespace` / `self.actor_id` /
    /// `self.visible_namespaces` for this call's namespace resolution, gate
    /// request, and token minting. The registry's own fields are never mutated,
    /// so concurrent calls with different (or no) identity are independent.
    /// See `docs/api/pack.md#dispatch_with_identity` for why this enables one warm
    /// registry to serve many attribution identities over a shared backend.
    pub async fn dispatch_with_identity(
        &self,
        verb: &str,
        params: Value,
        identity: Option<RequestIdentity>,
    ) -> Result<Value, RuntimeError> {
        self.dispatch_with_disposition(verb, params, identity)
            .await
            .map_err(DispatchError::into_source)
    }

    /// Dispatch a nested verb in the storage scope of an already-authorized
    /// outer token.
    ///
    /// The gate checks the call as [`Self::dispatch_with_identity`] does with
    /// [`RequestIdentity::from_token`]: the outer token's actor and namespace.
    /// When `params` carries no `namespace`, the handler's token is the outer
    /// token's scope (its write namespace, its read set and its explicit
    /// namespace input) instead of the default `local` scope, so a call the
    /// outer request made in one namespace runs its target there without a
    /// `namespace` key being added to the target's arguments. A `namespace`
    /// in `params` is read as on any dispatch.
    pub async fn dispatch_in_scope(
        &self,
        verb: &str,
        params: Value,
        scope: &NamespaceToken,
    ) -> Result<Value, RuntimeError> {
        let identity = RequestIdentity::from_token(scope);
        self.dispatch_with_authority_boxed(verb, params, Some(identity), false, Some(scope))
            .await
            .map_err(DispatchError::into_source)
    }

    /// Dispatch with provenance for this operation's own domain result.
    /// Errors returned by a nested dispatch remain handler errors at this boundary.
    pub async fn dispatch_with_disposition(
        &self,
        verb: &str,
        params: Value,
        identity: Option<RequestIdentity>,
    ) -> Result<Value, DispatchError> {
        self.dispatch_with_authority_boxed(verb, params, identity, false, None)
            .await
    }

    /// Build the dispatch future inside this plain function and box it.
    ///
    /// An unoptimized build reserves room in an async function's poll frame for
    /// every future that function constructs, and a future that holds another
    /// inline is at least as large as the one it holds. The dispatch future is
    /// large, so constructed inline in each `dispatch_*` entry point it was
    /// copied into every frame between the request layer and the pack handler.
    /// Built here, it is constructed in a frame that returns before the first
    /// poll, and every caller holds one pointer.
    fn dispatch_with_authority_boxed<'a>(
        &'a self,
        verb: &'a str,
        params: Value,
        identity: Option<RequestIdentity>,
        actor_verified: bool,
        scope: Option<&'a NamespaceToken>,
    ) -> Pin<Box<dyn Future<Output = Result<Value, DispatchError>> + Send + 'a>> {
        // The binding is resolved once per dispatch and handed to every step that needs it.
        let binding = self.binding_for_verb(verb);
        let dispatch =
            self.dispatch_with_authority(verb, params, identity, actor_verified, scope, binding);
        let Some(binding) = binding else {
            return Box::pin(dispatch);
        };
        // The handler's own touches already refused it (`bound_handler`). This watch also takes
        // the steps before and after the handler, so a reply none of whose touches the handler
        // made is withheld too. An error computed after a touch may rest on what the SQLite
        // backend held, so it is withheld like a reply.
        Box::pin(async move {
            let (result, touches) =
                crate::core_stores::watch_local_touches(binding, dispatch).await;
            match (result, touches.refusal(binding, verb)) {
                (Err(error), _)
                    if matches!(error.source(), RuntimeError::BackendTouched { .. }) =>
                {
                    Err(error)
                }
                (Ok(_), Some(refusal)) => Err(DispatchError::after_handler(refusal, true)),
                (Err(error), Some(refusal)) => {
                    Err(DispatchError::new(refusal, error.disposition()))
                }
                (result, None) => result,
            }
        })
    }

    /// The core-store binding that governs `verb`: that of the pack that owns it (the pack
    /// dispatch selects), or the registry-wide binding when that pack has none of its own.
    fn binding_for_verb(&self, verb: &str) -> Option<&crate::core_stores::CoreStoreBinding> {
        if self.core_stores.is_unbound() {
            return None;
        }
        let owner = self.packs.iter().find(|pack| {
            pack.handlers().iter().any(|handler| handler.name == verb)
                || pack.mounted_namespace().is_some_and(|prefix| {
                    verb.strip_prefix(prefix)
                        .is_some_and(|suffix| suffix.starts_with('.'))
                })
        });
        self.core_stores.for_pack(owner.map(|pack| pack.name()))
    }

    /// Run one handler under a bound core store's touch watch. A handler that reached the
    /// runtime's own SQLite backend, from its own task or any other, refuses with
    /// [`RuntimeError::BackendTouched`] in place of its outcome, before the dispatch's audit row
    /// is written. Without a binding the handler runs as is.
    async fn bound_handler<T, F>(
        binding: Option<&crate::core_stores::CoreStoreBinding>,
        verb: &str,
        handler: F,
    ) -> Result<T, RuntimeError>
    where
        F: Future<Output = Result<T, RuntimeError>>,
    {
        let Some(binding) = binding else {
            return handler.await;
        };
        let (result, touches) = crate::core_stores::watch_local_touches(binding, handler).await;
        match (result, touches.refusal(binding, verb)) {
            (Err(error @ RuntimeError::BackendTouched { .. }), _) => Err(error),
            (_, Some(refusal)) => Err(refusal),
            (result, None) => result,
        }
    }

    async fn dispatch_with_authority(
        &self,
        verb: &str,
        params: Value,
        identity: Option<RequestIdentity>,
        actor_verified: bool,
        scope: Option<&NamespaceToken>,
        binding: Option<&crate::core_stores::CoreStoreBinding>,
    ) -> Result<Value, DispatchError> {
        // help=true interception: short-circuit before gate/pack.
        if params.get("help").and_then(Value::as_bool) == Some(true) {
            let result = match self.describe_verb(verb) {
                Ok(value) => Ok(value),
                Err(error) => match self.mounted_verb_catalog().await {
                    Ok(catalog) => catalog
                        .into_iter()
                        .find(|entry| entry["verb"] == verb)
                        .ok_or(error),
                    Err(error) => Err(error),
                },
            };
            return result.map_err(DispatchError::before_dispatch);
        }
        // A bound core store serves some verbs only; every other verb would reach the SQLite
        // backend this deployment did not choose, so it refuses before the gate and the handler.
        if let Some(binding) = binding {
            if !binding.serves(verb) {
                return Err(DispatchError::before_dispatch(
                    RuntimeError::BackendUnserved {
                        backend: binding.backend().to_owned(),
                        verb: verb.to_owned(),
                    },
                ));
            }
        }
        // Resolve namespace before `params` is moved into pack.dispatch, so the
        // post-dispatch hook can reference it.
        //
        // Absent `namespace` and a present-but-malformed `namespace` are
        // different cases. A present non-string value (null, number, bool,
        // array, object) is explicit caller input that failed to parse and
        // must fail closed, not silently coerce to the default namespace.
        // Only a genuinely absent key defaults. Shared with the multi-backend
        // coordinator intercept via `resolve_explicit_namespace` so every MCP
        // ingress path applies the same fail-closed rule.
        let explicit_namespace = params.get("namespace").is_some_and(Value::is_string);
        // The caller-supplied correlation id (khive#948), if any. Read once
        // here so it is in scope for every audit-append site below,
        // including the ones that run before pack dispatch is attempted.
        let request_id: Option<u64> = identity.as_ref().and_then(|id| id.request_id);
        // Thread the configured actor identity into the gate request so the
        // gate can distinguish human vs agent callers at the dispatch seam.
        // Resolved once via the shared actor-identity policy and reused for
        // token minting below, so the gate's notion of "who is the caller"
        // and the storage token's notion can never drift apart.
        let mut gate_req = self
            .gate_request_with_identity(verb, &params, identity.as_ref())
            .map_err(DispatchError::before_dispatch)?;
        let ns = gate_req.namespace.clone();
        let resolved_actor = gate_req.actor.clone();
        // ADR-007 declared verbs: a call that names a namespace keeps the default read set
        // beside it, and the Gate is told so before it decides. A call dispatched with no
        // namespace of its own inside a declared call reads that call's set, and its own
        // Gate request says so.
        let declared_default_read = if explicit_namespace {
            self.default_read_verbs.contains(verb)
        } else {
            scope.is_some_and(NamespaceToken::declared_default_read)
        };
        gate_req.context.declared_default_read = declared_default_read;

        // Mint the authorized storage token at the dispatch boundary, before the
        // Gate is consulted: the Gate request carries the namespace this token
        // writes and the set it reads (ADR-007), taken from the token itself. A
        // denied call drops the token unused.
        //
        // Writes pin to `local` by default. Actor identity and config
        // `[actor] id` are attribution and gate-context inputs only: they
        // never route storage. The explicit `namespace=` request param is a
        // precise single-namespace escape: the caller deliberately
        // reads/writes exactly that one set; it is NOT widened by `visible_namespaces`.
        //
        // When actor_id is configured, mint a token carrying that actor
        // label so that comm.inbox applies the to_actor filter for directed delivery.
        // Otherwise, use ActorRef::anonymous() and inbox falls back to party-line.
        // `actor_id_str` already reflects the per-request identity override
        // when supplied (resolved above into `resolved_actor`, mirrored into
        // the gate request). Reusing the same value here guarantees the
        // gate's actor and the storage token's actor can never diverge.
        //
        // On the default (no explicit `namespace=`) path, the read scope
        // widens to `['local'] ∪ visible_namespaces` (baked, or the
        // per-request override). `'local'` is always included
        // (mint_with_visibility deduplicates). Writes remain pinned to
        // `'local'`. Per-actor distinctions use view-layer tag filters
        // (assignee, actor_id, from/to), not namespace partitions. `ns`/
        // `explicit_namespace` were already validated above: reuse them
        // instead of re-reading `params["namespace"]` with `as_str()`, which
        // would silently drop malformed non-string values again.
        //
        // The default read set is computed on both paths. The explicit escape
        // reads only `ns` and keeps the default set beside it, so a handler can
        // tell a record the request narrowed away from one the caller cannot
        // read at all. Nothing is read through it (ADR-048 section 9), except
        // context_entity_id on the gtd task writes, which resolves within this set
        // (ADR-019 Amendment 12).
        //
        // A call under a request scope (`dispatch_as_with_scope`, ADR-007) reads
        // exactly the scope's read set on every path, with neither `local` nor the
        // actor's namespace added, and a call that names no namespace writes the
        // namespace its Gate request names: the scope's write namespace, or the
        // namespace of the token a nested dispatch was made from.
        let request_scope = identity
            .as_ref()
            .and_then(RequestIdentity::request_scope)
            .cloned();
        let default_extra = if let Some(request_scope) = &request_scope {
            request_scope.read().to_vec()
        } else {
            let mut extra_visible: Vec<Namespace> = match identity.as_ref() {
                Some(id) => id
                    .parsed_visible_namespaces()
                    .map_err(DispatchError::before_dispatch)?,
                None => self.visible_namespaces.clone(),
            };
            // ADR-007 Rev 4 Rule 3b, applied once at the seam every identity
            // path shares: a non-`local` actor reads its own namespace by
            // default (its episodic memories land there), whether the identity
            // came from the config loader, a daemon frame, a scheduled replay
            // or an embedding host. Writes stay pinned to `local` (Rule 0).
            if let Some(actor_namespace) = resolved_actor
                .binding_id()
                .filter(|id| *id != Namespace::LOCAL)
                .and_then(|id| Namespace::parse(id).ok())
            {
                extra_visible.push(actor_namespace);
            }
            extra_visible.push(Namespace::local()); // 'local' always readable; mint dedups
            extra_visible
        };
        let token = if explicit_namespace {
            // Explicit escape: precise single-namespace scope, read+write. NOT widened.
            let default_visible = match &request_scope {
                Some(request_scope) => request_scope.read().to_vec(),
                None => NamespaceToken::mint_with_visibility(
                    Namespace::local(),
                    default_extra.clone(),
                    resolved_actor.clone(),
                )
                .visible_namespaces()
                .to_vec(),
            };
            // A declared verb writes `ns` and reads the default set beside it (ADR-007).
            let read_extra = if declared_default_read {
                default_extra
            } else {
                Vec::new()
            };
            NamespaceToken::mint_with_visibility(ns.clone(), read_extra, resolved_actor)
                .with_default_visible(default_visible)
        } else if let Some(scope) = scope {
            // A nested dispatch with no namespace of its own keeps the outer
            // token's storage scope (`dispatch_in_scope`).
            NamespaceToken::mint_with_visibility(
                scope.namespace().clone(),
                scope.visible_namespaces().to_vec(),
                resolved_actor,
            )
            .with_default_visible(scope.default_visible_namespaces().to_vec())
        } else if request_scope.is_some() {
            // Under a request scope: write the Gate request's namespace, read the scope's set.
            NamespaceToken::mint_with_visibility(ns.clone(), default_extra, resolved_actor)
        } else {
            // Default path: write namespace = local; read scope = ['local'] ∪ visible_namespaces.
            NamespaceToken::mint_with_visibility(Namespace::local(), default_extra, resolved_actor)
        }
        .with_gate_namespace(ns.clone())
        .with_declared_default_read(declared_default_read)
        .with_gate_explicit_namespace(
            params
                .get("namespace")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    scope
                        .and_then(NamespaceToken::gate_explicit_namespace)
                        .map(str::to_owned)
                }),
        )
        .with_request_id(request_id)
        .with_actor_verified(actor_verified)
        .with_owned_namespaces(match &request_scope {
            Some(request_scope) => request_scope.owned().to_vec(),
            None => self.owned_namespaces_for(identity.as_ref()),
        })
        .with_process_ref(match identity.as_ref() {
            Some(id) => id.process_ref.clone(),
            None => crate::config::process_ref_from_env(),
        })
        .with_request_scope(request_scope);
        gate_req = self.scope_for_call(gate_req, verb, &params, &token);

        // Consult the gate.
        //
        // - Ok(Allow) → proceed to pack dispatch (tracing + optional EventStore).
        // - Ok(Deny) → emit audit, persist if store configured, return PermissionDenied.
        // - Err(_) → emit an outage audit and return GateUnavailable.
        let gate_decision = khive_gate::check_with_mailbox_policy(self.gate.as_ref(), &gate_req);
        let (gate_blocked, mut deferred_audit) = match gate_decision {
            Ok(decision) => {
                let is_deny = matches!(decision, GateDecision::Deny { .. });

                // Emit audit event via tracing.
                let audit = masked_audit_event(&gate_req, &decision, self.gate.impl_name());
                tracing::info!(
                    audit_event = %serde_json::to_string(&audit)
                        .unwrap_or_else(|_| "{\"error\":\"serialize\"}".into()),
                    "gate.check"
                );

                // Drain only the runtime retained with this audit sink. The
                // owned batch has released its ledger guard before any append.
                // Namespace/actor and the best-effort audit path stay unchanged.
                if let (Some(store), Some(runtime)) = (&self.event_store, &self.config_lock_runtime)
                {
                    for (key, value) in runtime.drain_config_locked() {
                        let payload = serde_json::json!({ "key": key, "value": value });
                        let storage_event = Event::new(
                            gate_req.namespace.as_str(),
                            "config.lock",
                            EventKind::ConfigLocked,
                            SubstrateKind::Event,
                            format!("{}:{}", gate_req.actor.kind, gate_req.actor.id),
                        )
                        .with_payload(payload);
                        // ConfigLocked is pure observability: the helper
                        // never returns `Err` for it, so there is
                        // nothing to fold.
                        let _ = append_audit_event_best_effort(
                            self.audit_batch.as_ref(),
                            store,
                            storage_event,
                            "config.lock",
                            crate::audit_batch::AuditProducer::ConfigLocked,
                            false,
                        )
                        .await;
                    }
                }

                // Every Allow-outcome audit row defers its append until pack
                // dispatch returns, so the row can carry the measured
                // dispatch time in `duration_us` (persisting before dispatch
                // ran always recorded the `Event::new` default of 0). A
                // singleton `link` call (no `links` bulk array) additionally
                // enriches the deferred row with the created/resolved edge
                // fields (schema v2) once dispatch resolves. Denied calls
                // have no dispatch to wait for and keep the immediate v1
                // append below.
                //
                // Accepted trade-off for ordinary verbs: a crash between this
                // Allow decision and the deferred append loses the audit row.
                // `git.digest` narrows the caller-visible contract below: it
                // never returns success until the deferred receipt append is
                // confirmed, though a process crash can still leave committed
                // ingest writes with no response and no completed receipt.
                let defer_audit = !is_deny;

                // Persist to EventStore immediately only for denied calls;
                // the receipt rides on the refusal so the caller can cite
                // the row.
                let reason = if is_deny {
                    let reason = match decision {
                        GateDecision::Deny { reason } => reason,
                        _ => String::new(),
                    };
                    let receipt = match &self.event_store {
                        Some(store) => {
                            // ADR-103 Decision (a): the closed `work_class` enum
                            // is stamped on every event, denial included -- only
                            // `resource.cost_unit` is scoped to a successful
                            // dispatch by Amendment 1. `base_resource_payload()`
                            // carries `work_class` alone, no `cost_unit` key.
                            let storage_event = self.build_dispatch_audit_event(
                                &gate_req,
                                &audit,
                                EventOutcome::Denied,
                                Some(crate::cost_unit::base_resource_payload(request_id)),
                            );
                            // This path always returns `PermissionDenied`
                            // below, so there is no success outcome to fold a
                            // commit failure into; the receipt says whether
                            // the row exists.
                            self.append_gate_denied_row(store, storage_event, verb)
                                .await
                        }
                        None => crate::error::DenialReceipt::no_store(),
                    };
                    Some((reason, receipt))
                } else {
                    None
                };
                let deferred = if defer_audit { Some(audit) } else { None };
                (reason, deferred)
            }
            Err(err) => {
                return Err(DispatchError::before_dispatch(
                    self.gate_unavailable_error(&gate_req, &err, request_id, None)
                        .await,
                ));
            }
        };

        // Hard enforcement: Deny is authoritative.
        if let Some((reason, receipt)) = gate_blocked {
            return Err(DispatchError::before_dispatch(
                RuntimeError::PermissionDenied {
                    verb: verb.to_string(),
                    reason,
                    receipt: Box::new(receipt),
                },
            ));
        }

        for pack in self.packs.iter().filter(|_| !self.is_verb_disabled(verb)) {
            let handler_def = pack.handlers().iter().find(|v| v.name == verb);
            let mounted_name = pack.mounted_namespace().and_then(|prefix| {
                verb.strip_prefix(prefix)
                    .and_then(|suffix| suffix.strip_prefix('.'))
            });
            if handler_def.is_some() || mounted_name.is_some() {
                let definition = if let Some(name) = mounted_name {
                    pack.mounted_catalog().await.and_then(|catalog| {
                        catalog
                            .into_iter()
                            .find(|definition| definition.name == name)
                            .map(Some)
                            .ok_or_else(|| RuntimeError::UnknownVerb(verb.to_owned()))
                    })
                } else {
                    Ok(None)
                };
                // Strip `namespace` from params before forwarding to packs.
                // The registry has already consumed it to mint the NamespaceToken.
                //
                // Exception: if the handler's own `params` schema declares
                // `"namespace"` as a valid field (e.g. brain.bind, brain.unbind,
                // brain.bindings, brain.resolve), the field is a *business* argument
                // — not a transport routing key — and must be passed through
                // unchanged. Stripping it would silently default the binding to the
                // "*" wildcard, broadening profile scope across namespaces.
                let handler_accepts_namespace = handler_def
                    .is_some_and(|h| h.params.iter().any(|p| p.name == "namespace"))
                    || definition
                        .as_ref()
                        .ok()
                        .and_then(|value| value.as_ref())
                        .is_some_and(|definition| {
                            definition
                                .input_schema
                                .get("properties")
                                .is_some_and(|properties| properties.get("namespace").is_some())
                        });
                let mut params = if !handler_accepts_namespace {
                    if let Value::Object(mut map) = params {
                        map.remove("namespace");
                        Value::Object(map)
                    } else {
                        params
                    }
                } else {
                    params
                };
                if let Some(handler) = handler_def {
                    crate::params::integer_params_from_whole_floats(&mut params, handler.params);
                }
                let dispatch_start = Instant::now();
                let mounted_audit = definition.as_ref().ok().and_then(|v| v.as_ref()).map(|v| {
                    serde_json::json!({"mount": pack.name(), "effect": v.effect, "generation": v.generation})
                });
                let capture_recall_hook = verb == "memory.recall"
                    && self.dispatch_hook.is_some()
                    && params.get("fields").is_some_and(|fields| !fields.is_null());
                let ((result, recall_evidence), search_arms) = crate::search_audit::capture(
                    verb == "search",
                    crate::recall_hook::capture(capture_recall_hook, async {
                        let handler = Self::bound_handler(binding, verb, async {
                            match definition {
                                Ok(Some(definition)) => {
                                    pack.dispatch_mounted(&definition, verb, params, self, &token)
                                        .await
                                }
                                Ok(None) => pack.dispatch(verb, params, self, &token).await,
                                Err(error) => Err(error),
                            }
                        });
                        if pack.name() == "gtd" && is_gtd_write_verb(verb) {
                            capture_dispatch_evidence(handler).await
                        } else {
                            (handler.await, GtdDispatchCapture::default())
                        }
                    }),
                )
                .await;
                let (mut result, gtd_evidence) = result;
                let domain_succeeded = result.is_ok();
                let dispatch_us = dispatch_start.elapsed().as_micros() as i64;

                // Unlike ordinary audit rows, a successful `git.digest`
                // response is returned only after its complete report has
                // been durably persisted as a schema-v2 audit receipt. The
                // receipt helper borrows the deferred audit row so malformed
                // handler output can still fall back to one generic Error
                // audit. Handler errors use that same ordinary path below.
                let git_digest_receipt_outcome = if verb == "git.digest" && result.is_ok() {
                    let resource = result.as_ref().ok().map(|value| {
                        crate::cost_unit::resource_payload(
                            verb,
                            &gate_req.args,
                            value,
                            || pack.registered_embedding_model_names().len() as i64,
                            request_id,
                        )
                    });
                    Some(
                        persist_git_digest_receipt(
                            self.event_store.as_ref(),
                            self.audit_batch.as_ref(),
                            self.gate.as_ref(),
                            &gate_req,
                            deferred_audit.as_ref(),
                            &mut result,
                            dispatch_us,
                            resource,
                        )
                        .await,
                    )
                } else {
                    None
                };

                // Append the deferred Allow-outcome audit row now that
                // dispatch has resolved, so `duration_us` carries the
                // measured `dispatch_us` instead of the `Event::new` default
                // of 0. A successful singleton `link` call enriches the row
                // with the created/resolved edge (schema v2); anything that
                // cannot be enriched, or is not a singleton `link` call,
                // falls back to the generic v1 audit shape so no audit row
                // is ever dropped for the deferred path.
                let needs_generic_audit = git_digest_receipt_outcome.is_none()
                    || git_digest_receipt_outcome == Some(GitDigestReceiptOutcome::BuildRejected);
                if let (true, Some(audit)) = (needs_generic_audit, deferred_audit.take()) {
                    if let Some(store) = &self.event_store {
                        let observed =
                            observe_bindings(self.gate.as_ref(), &gate_req, result.as_ref().ok());
                        let success_row = self.audit_success_row_action_observed(
                            verb,
                            result.as_ref().ok(),
                            observed.is_some(),
                        );
                        let is_link_singleton =
                            verb == "link" && gate_req.args.get("links").is_none();
                        // Read-only pass over `result` first: every arm below
                        // only needs `audit_outcome` afterward, and folding a
                        // failure into `result` requires a mutable borrow
                        // that cannot coexist with the `&result` match below.
                        let audit_outcome: Result<(), AuditObligationFailure> = match &result {
                            _ if success_row.is_skipped() => Ok(()),
                            Ok(ok_val) if is_link_singleton => {
                                // ADR-103 Amendment 1: `link` (singleton or
                                // bulk) has no embedding-bearing path — edges
                                // carry no embedded body — so cost_unit is
                                // always base_weight("link") alone. The
                                // registered-model closure is never invoked
                                // (per_item_weight("link", ..) short-circuits
                                // to 0 before `model_count` reads it).
                                let resource = crate::cost_unit::resource_payload(
                                    verb,
                                    &gate_req.args,
                                    ok_val,
                                    || pack.registered_embedding_model_names().len() as i64,
                                    request_id,
                                );
                                match link_audit_success_from_result(audit.clone(), ok_val) {
                                    Some((edge_id, mut payload)) => {
                                        if let Value::Object(ref mut map) = payload {
                                            map.insert("resource".to_string(), resource);
                                        }
                                        let mut storage_event = Event::new(
                                            gate_req.namespace.as_str(),
                                            gate_req.verb.as_str(),
                                            EventKind::Audit,
                                            SubstrateKind::Event,
                                            format!(
                                                "{}:{}",
                                                gate_req.actor.kind, gate_req.actor.id
                                            ),
                                        )
                                        .with_outcome(EventOutcome::Success)
                                        .with_target(edge_id)
                                        .with_payload(payload)
                                        .with_payload_schema_version(2)
                                        .with_duration_us(dispatch_us);
                                        stamp_client_cwd(&mut storage_event, &gate_req);
                                        stamp_observed_bindings(
                                            &mut storage_event,
                                            observed.as_deref(),
                                        );
                                        append_audit_event_best_effort(
                                            self.audit_batch.as_ref(),
                                            store,
                                            storage_event,
                                            verb,
                                            crate::audit_batch::AuditProducer::DispatchSucceeded,
                                            self.admission_degrade_safe(verb),
                                        )
                                        .await
                                    }
                                    None => {
                                        tracing::warn!(
                                            verb,
                                            "link audit v2 enrichment parse failed; \
                                             falling back to v1 audit shape"
                                        );
                                        let mut storage_event = self
                                            .build_dispatch_audit_event(
                                                &gate_req,
                                                &audit,
                                                EventOutcome::Success,
                                                Some(resource),
                                            )
                                            .with_duration_us(dispatch_us);
                                        stamp_observed_bindings(
                                            &mut storage_event,
                                            observed.as_deref(),
                                        );
                                        append_audit_event_best_effort(
                                            self.audit_batch.as_ref(),
                                            store,
                                            storage_event,
                                            verb,
                                            crate::audit_batch::AuditProducer::DispatchSucceeded,
                                            self.admission_degrade_safe(verb),
                                        )
                                        .await
                                    }
                                }
                            }
                            _ => {
                                // The persisted audit outcome must reflect
                                // the dispatch result, not be hardcoded to
                                // Success — otherwise a failed dispatch is
                                // recorded as successful work and disappears
                                // from `outcome=error` queries.
                                //
                                // ADR-103 Amendment 1: `resource.cost_unit` is
                                // computed ONLY on a successful dispatch —
                                // there is no handler `Value` to read
                                // `item_count` from on an error, and the
                                // amendment's "absence has exactly two
                                // meanings" rule requires the field be
                                // omitted, never defaulted to 0, on an
                                // errored dispatch. `work_class` itself is
                                // NOT one of those two omission cases
                                // (ADR-103 Decision (a) stamps it on every
                                // event), so an errored dispatch still gets
                                // `resource: {"work_class": "interactive"}`,
                                // just with no `cost_unit` key.
                                let (outcome, resource) = match &result {
                                    Ok(ok_val) => (
                                        EventOutcome::Success,
                                        Some(success_row.resource(
                                            crate::cost_unit::resource_payload(
                                                verb,
                                                &gate_req.args,
                                                ok_val,
                                                || {
                                                    pack.registered_embedding_model_names().len()
                                                        as i64
                                                },
                                                request_id,
                                            ),
                                        )),
                                    ),
                                    Err(_) => (
                                        EventOutcome::Error,
                                        Some(crate::cost_unit::base_resource_payload(request_id)),
                                    ),
                                };
                                let producer = if result.is_ok() {
                                    crate::audit_batch::AuditProducer::DispatchSucceeded
                                } else {
                                    crate::audit_batch::AuditProducer::DispatchFailed
                                };
                                let mut storage_event = self
                                    .build_dispatch_audit_event(
                                        &gate_req, &audit, outcome, resource,
                                    )
                                    .with_duration_us(dispatch_us);
                                if let Ok(value) = &result {
                                    enrich_brain_feedback_batch_success(
                                        &mut storage_event,
                                        &gate_req,
                                        value,
                                    );
                                    self.enrich_audit_subject_success(
                                        &mut storage_event,
                                        verb,
                                        value,
                                    );
                                    enrich_stream_truncate_success(
                                        &mut storage_event,
                                        &gate_req,
                                        value,
                                    );
                                    enrich_search_success(
                                        &mut storage_event,
                                        &gate_req,
                                        value,
                                        search_arms,
                                    );
                                    enrich_update_record_success(
                                        &mut storage_event,
                                        &gate_req,
                                        value,
                                    );
                                }
                                if let Err(error) = &result {
                                    stamp_handler_error(&mut storage_event, error);
                                }
                                stamp_observed_bindings(&mut storage_event, observed.as_deref());
                                if let Some(diagnostic) =
                                    gtd_evidence.diagnostic(&gate_req.namespace)
                                {
                                    storage_event.payload[DIAGNOSTIC_KEY] =
                                        serde_json::json!(diagnostic);
                                }
                                if let Some(metadata) = &mounted_audit {
                                    storage_event.payload["mounted_tool"] = metadata.clone();
                                }
                                append_audit_event_best_effort(
                                    self.audit_batch.as_ref(),
                                    store,
                                    storage_event,
                                    verb,
                                    producer,
                                    self.admission_degrade_safe(verb),
                                )
                                .await
                            }
                        };
                        // Only a would-be-success dispatch can be flipped by
                        // an obligation failure (ADR-133 D2/D3/D4): an
                        // already-erroring dispatch (DispatchFailed producer)
                        // keeps its original error, matching
                        // `fold_audit_obligation`'s contract.
                        result =
                            fold_audit_obligation(result, audit_outcome, std::convert::identity);
                    }
                }

                // Post-dispatch hook: fires on success, opt-in.
                if let (Ok(ref ok_val), Some(hook)) = (&result, &self.dispatch_hook) {
                    let mut dispatch_event = Event::new(
                        ns.as_str(),
                        verb,
                        EventKind::Audit,
                        SubstrateKind::Event,
                        pack.name(),
                    )
                    .with_outcome(EventOutcome::Success)
                    .with_duration_us(dispatch_us);

                    if verb == "memory.recall" {
                        let evidence = recall_evidence.unwrap_or_else(|| {
                            crate::recall_hook::RecallHookEvidence::from_result(ok_val)
                        });
                        dispatch_event = evidence.attach(dispatch_event);
                    }

                    let dispatch_view = EventView {
                        event: dispatch_event,
                        observations: Vec::new(),
                    };
                    let hook = Arc::clone(hook);
                    hook.on_dispatch(&dispatch_view).await;
                }

                // Recently-referenced ring admission: only by-id touches admit
                // an id. Runs unconditionally (not gated on `dispatch_hook`,
                // which is opt-in) because the ring is a core
                // dispatch-boundary capability, not an observer.
                //
                // Keyed on `token.namespace()`, NOT `ns`: `ns` is the
                // gate-resolved namespace, which on the default
                // (non-explicit) dispatch path can be a non-local
                // `default_namespace` (e.g. "foreign") while the storage
                // token that actually created/touched the record is pinned
                // to `local`. The ring must be keyed on the namespace the
                // record actually lives in: the same namespace
                // `resolve_reference`'s ring lookup uses: or admission and
                // lookup silently diverge on any non-local `default_namespace`
                // config.
                if let Ok(ref ok_val) = result {
                    let admissions = crate::reference_ring::ring_admissions_for(verb, ok_val);
                    if !admissions.is_empty() {
                        let actor_key = format!("{}:{}", gate_req.actor.kind, gate_req.actor.id);
                        for (id, name) in admissions {
                            self.reference_ring.admit(
                                token.namespace().as_str(),
                                &actor_key,
                                id,
                                name,
                            );
                        }
                    }
                }

                return result
                    .map_err(|error| DispatchError::after_handler(error, domain_succeeded));
            }
        }

        // No pack owns this verb: the gate allowed it, but no dispatch runs.
        // Persist the deferred audit row now (duration stays at the
        // `Event::new` default of 0 — no dispatch occurred to measure) so an
        // allowed-but-unknown verb is never silently dropped from the audit
        // trail (matches the "no audit row is ever dropped" contract above).
        let failure = self.unknown_verb_error(verb);
        if let Some(audit) = deferred_audit.take() {
            if let Some(store) = &self.event_store {
                // Dispatch is about to return `UnknownVerb` below (no pack
                // owns this verb), so the persisted outcome must be `Error`,
                // not `Success`. `work_class` is still stamped (ADR-103
                // Decision (a)); `resource.cost_unit` is omitted, matching
                // every other errored-dispatch row.
                let mut storage_event = self.build_dispatch_audit_event(
                    &gate_req,
                    &audit,
                    EventOutcome::Error,
                    Some(crate::cost_unit::base_resource_payload(request_id)),
                );
                stamp_error_class(&mut storage_event, failure.audit_error_class());
                stamp_observed_bindings(
                    &mut storage_event,
                    observe_bindings(self.gate.as_ref(), &gate_req, None).as_deref(),
                );
                // Dispatch already returns `UnknownVerb` below regardless, so
                // — as with the deny paths above — there is no success
                // outcome to fold a commit failure into.
                let _ = append_audit_event_best_effort(
                    self.audit_batch.as_ref(),
                    store,
                    storage_event,
                    verb,
                    crate::audit_batch::AuditProducer::UnknownVerb,
                    false,
                )
                .await;
            }
        }

        // Verb-visibility handler names, precomputed at build() time (internal
        // subhandlers are excluded so they are not advertised in the
        // unknown-verb error).
        Err(DispatchError::before_dispatch(failure))
    }

    /// Dispatch a verb under an out-of-band verified actor identity.
    ///
    /// `verified_actor` is a typed [`VerifiedActor`] (constructor rejects blank
    /// identifiers) — only code holding a `VerbRegistry` handle can supply it.
    /// `dispatch_as` never reads `params["actor"]` to derive the effective actor;
    /// individual verbs may still accept an `actor` field for their own documented
    /// business semantics, unrelated to the acting principal. Every pack handler
    /// that reads "who is calling" resolves it from the `NamespaceToken` the
    /// dispatch boundary mints, so `verified_actor` becomes exactly the principal
    /// those handlers observe.
    ///
    /// Uses the registry's construction-baked namespace scope and records host
    /// verification on the handler token. The ordinary Gate still decides
    /// whether the call can proceed.
    /// See `docs/api/pack.md#dispatch_as` for the embedding-host use case and the
    /// blank-identifier safety rationale.
    pub async fn dispatch_as(
        &self,
        verb: &str,
        params: Value,
        verified_actor: VerifiedActor,
    ) -> Result<Value, RuntimeError> {
        let identity = RequestIdentity {
            namespace: self.default_namespace.clone(),
            actor_id: Some(verified_actor.into_inner()),
            visible_namespaces: self
                .visible_namespaces
                .iter()
                .map(|ns| ns.as_str().to_string())
                .collect(),
            owned_namespaces: self
                .owned_namespaces
                .iter()
                .map(|ns| ns.as_str().to_string())
                .collect(),
            process_ref: crate::config::process_ref_from_env(),
            request_id: None,
            scope: None,
        };
        self.dispatch_with_authority_boxed(verb, params, Some(identity), true, None)
            .await
            .map_err(DispatchError::into_source)
    }

    /// Dispatch a verb under an out-of-band verified actor identity, with the
    /// namespaces of `scope` in place of the registry's baked lists (ADR-007, a
    /// read set chosen per request by a verified host).
    ///
    /// The call is made as [`Self::dispatch_as`] makes it, the actor marked as
    /// verified. It reads exactly `scope.read()`: dispatch adds neither `local`
    /// nor the actor's own namespace, and the handler token's default read set is
    /// `scope.read()` too. A call that names no `namespace` writes
    /// `scope.write()`. A call that names one outside `scope.read()` is refused as
    /// invalid input naming it, before the Gate check, and nothing is read or
    /// written. `scope.owned()` replaces the registry's owned namespaces. A nested
    /// dispatch made from the handler's token through
    /// [`RequestIdentity::from_token`] keeps the scope. The scope bounds what a
    /// call lists, searches, recalls and traverses and where it writes by
    /// default, not what it reaches by id.
    ///
    /// The host is trusted for the scope as it is for the actor: only code
    /// holding a `VerbRegistry` can pass either, and the runtime compares neither
    /// with a baked list. The Gate still decides whether the call proceeds, and
    /// its request carries `scope.read()` as the read set.
    ///
    /// Returns `RuntimeError::InvalidInput`, before anything runs, when
    /// `scope.owned()` lists the verified actor's own id.
    pub async fn dispatch_as_with_scope(
        &self,
        verb: &str,
        params: Value,
        verified_actor: VerifiedActor,
        scope: RequestScope,
    ) -> Result<Value, RuntimeError> {
        if scope
            .owned()
            .iter()
            .any(|namespace| namespace.as_str() == verified_actor.as_str())
        {
            return Err(RuntimeError::InvalidInput(
                "RequestScope: owned must not list the verified actor's own id".to_string(),
            ));
        }
        let as_strings = |namespaces: &[Namespace]| {
            namespaces
                .iter()
                .map(|namespace| namespace.as_str().to_string())
                .collect::<Vec<_>>()
        };
        let identity = RequestIdentity {
            namespace: scope.write().as_str().to_string(),
            actor_id: Some(verified_actor.into_inner()),
            visible_namespaces: as_strings(scope.read()),
            owned_namespaces: as_strings(scope.owned()),
            process_ref: crate::config::process_ref_from_env(),
            request_id: None,
            scope: Some(CallScope::new(scope)),
        };
        self.dispatch_with_authority_boxed(verb, params, Some(identity), true, None)
            .await
            .map_err(DispatchError::into_source)
    }
}
