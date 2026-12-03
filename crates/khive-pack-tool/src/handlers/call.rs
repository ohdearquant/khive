//! `tool.call`: decide, then run one registered tool (ADR-180 Amendment 9).

use khive_runtime::op_receipt::{self, OpReceipt};
use khive_runtime::{secret_gate, ReceiptRefusal};
use khive_types::{EventKind, SubstrateKind, ToolCalledPayload};

use super::*;
use crate::policy::GrantSpend;

const VERB: &str = "tool.call";

#[cfg(test)]
tokio::task_local! {
    /// Holds an allowed call between its decision and the spend of its use,
    /// so a test can decide two calls before either spends.
    pub(crate) static AFTER_DECISION: std::sync::Arc<tokio::sync::Barrier>;
}

/// A deny or ask at step 2: the decision object and the decision event's id.
fn decision_refusal(tool: &str, decision: Decision, decision_event_id: Uuid) -> RuntimeError {
    let id = decision
        .grant_id
        .clone()
        .or_else(|| decision.policy_id.clone());
    let object = json!({"decision": decision.decision, "source": decision.source, "id": id});
    RuntimeError::Khive(
        khive_types::KhiveError::unauthorized(format!(
            "{VERB} refused {tool:?}: decision {object}; file tool.request with it \
             (decision_event_id={decision_event_id})"
        ))
        .with_details(khive_types::Details::new_owned([
            ("decision", decision.decision),
            ("source", decision.source),
            ("id", id.unwrap_or_default()),
            ("decision_event_id", decision_event_id.to_string()),
        ])),
    )
}

/// Where an allowed call goes (item 4), or why it goes nowhere.
enum Target {
    Verb(String),
    Refused {
        class: &'static str,
        message: String,
        detail: Value,
    },
}

fn refused(class: &'static str, message: String, detail: Value) -> Target {
    Target::Refused {
        class,
        message,
        detail,
    }
}

/// Whether a verb decides the caller's grant on its own name: the `git` verbs
/// consult it, and `tool.correct_source` and `tool.restore` require it. Such a
/// verb spends or refuses a counted grant itself, so `tool.call` spends no use
/// for it.
fn decides_its_own_grant(verb: &str) -> bool {
    verb.starts_with("git.") || matches!(verb, "tool.correct_source" | "tool.restore")
}

/// The source checks of item 6 step 3, for a row that resolved. The scheme is
/// read exactly as `tool.register` stored it: the text before the first `:`,
/// compared case-sensitively.
fn target(
    rt: &KhiveRuntime,
    registry: &VerbRegistry,
    entity: &Entity,
    source: Option<&str>,
) -> Target {
    let name = entity.name.as_str();
    match source.and_then(|source| source.split_once(':')) {
        Some(("khive", _)) if name == VERB => refused(
            "calls_itself",
            format!("{VERB} does not dispatch a row named {VERB}"),
            json!({"tool": name}),
        ),
        // The row's pack is the one its decision was classified under (item
        // 3), so a verb that pack does not serve is not run under its name.
        Some(("khive", pack)) if !policy::served_by_pack(pack, name) => refused(
            "verb_not_served",
            format!("the pack {pack:?} this row names does not serve the verb {name:?}"),
            json!({"tool": name, "pack": pack}),
        ),
        Some(("khive", pack)) if !registry.has_verb(name) => refused(
            "verb_not_served",
            format!("no loaded pack serves the verb {name:?} this row names"),
            json!({"tool": name, "pack": pack}),
        ),
        Some(("khive", _)) => Target::Verb(name.to_string()),
        Some(("mcp", server)) => {
            // The same resolution the decision used for the mount's effect.
            let verb = format!("{server}.{}", policy::mount_tool_name(server, name));
            if rt.config().mounts.iter().any(|mount| mount.name == server) {
                refused(
                    "mount_call_unavailable",
                    format!("{VERB} does not yet dispatch {verb:?} to the mount {server:?}"),
                    json!({"tool": name, "server": server, "verb": verb}),
                )
            } else {
                refused(
                    "mount_not_configured",
                    format!(
                        "no mount named {server:?} is configured; a mount is declared under the \
                         `mounts` configuration key"
                    ),
                    json!({"tool": name, "server": server, "config_key": "mounts"}),
                )
            }
        }
        Some(("exec", _)) => refused(
            "use_exec_run",
            "an exec: row runs through exec.run, which needs a tree and the sandbox".to_string(),
            json!({"tool": name, "verb": "exec.run"}),
        ),
        _ => refused(
            "source_not_callable",
            format!(
                "{VERB} does not run a row whose source is {:?}",
                source.unwrap_or("")
            ),
            json!({"tool": name, "source": source}),
        ),
    }
}

/// The kinds of a khive error a record may name (item 9): what
/// [`failure_reason`] returns.
const ERROR_KINDS: &[&str] = &[
    "invalid_input",
    "not_found",
    "unknown_verb",
    "domain_error",
    "storage",
    "secret_detected",
    "audit_obligation",
    "internal",
    "other",
];

/// Every `error_class` a `tool_called` event may carry, with the reasons it
/// may carry beside it (ADR-180 Amendment 9 item 9). A class listed with no
/// reason is written with a null `error_reason`. Nothing outside this table is
/// written, and no member is derived from an error's text.
pub(crate) const RECORDED_ERRORS: &[(&str, &[&str])] = &[
    // Step 3, the source.
    ("not_registered", &[]),
    ("calls_itself", &[]),
    ("verb_not_served", &[]),
    ("mount_not_configured", &[]),
    ("mount_call_unavailable", &[]),
    ("tool_not_in_catalog", &[]),
    ("use_exec_run", &[]),
    ("source_not_callable", &[]),
    // Step 4, the use: spent, refused for a target that decides its own
    // grant, or a spend that failed, by the error's kind.
    ("grant_spent", &[]),
    ("counted_grant_not_admitted", &[]),
    ("spend_failed", ERROR_KINDS),
    // Step 5, the gate.
    ("permission_denied", &["gate_denied"]),
    ("gate_unavailable", &["gate_unavailable"]),
    // Step 5, a khive target's own error, by its kind.
    ("target_failed", ERROR_KINDS),
    // Step 5, a mounted target's error: the mount client's class and reason.
    (
        "tool_error",
        &[
            "mount_down",
            "mount_busy",
            "caller_cancelled",
            "credential_unavailable",
            "request_too_large",
            "invalid_arguments",
            "configured_tool_missing",
            "catalog_drift",
            "transport_closed",
            "foreign_error",
        ],
    ),
    (
        "tool_malformed",
        &["invalid_response", "response_too_large"],
    ),
    ("tool_timeout", &["deadline_exceeded"]),
];

/// Whether a class and reason pair is one [`RECORDED_ERRORS`] lists.
pub(crate) fn recorded_error_is_listed(class: Option<&str>, reason: Option<&str>) -> bool {
    match (class, reason) {
        (None, None) => true,
        (None, Some(_)) => false,
        (Some(class), None) => RECORDED_ERRORS
            .iter()
            .any(|(listed, reasons)| *listed == class && reasons.is_empty()),
        (Some(class), Some(reason)) => RECORDED_ERRORS
            .iter()
            .any(|(listed, reasons)| *listed == class && reasons.contains(&reason)),
    }
}

/// A closed reason for a target that failed (item 9): never the error's text.
fn failure_reason(error: &RuntimeError) -> &'static str {
    match error.refusal_source() {
        RuntimeError::InvalidInput(_) => "invalid_input",
        RuntimeError::NotFound(_) => "not_found",
        RuntimeError::UnknownVerb(_) => "unknown_verb",
        RuntimeError::Khive(_) => "domain_error",
        RuntimeError::Storage(_) | RuntimeError::Query(_) => "storage",
        RuntimeError::SecretDetected(_) => "secret_detected",
        RuntimeError::AuditObligation { .. } => "audit_obligation",
        RuntimeError::Internal(_) => "internal",
        _ => "other",
    }
}

struct Call<'a> {
    rt: &'a KhiveRuntime,
    token: &'a NamespaceToken,
    receipt_id: Uuid,
    decision_event_id: Uuid,
    payload: ToolCalledPayload,
}

impl Call<'_> {
    /// Append the call's `tool_called` event under the id minted before any
    /// dispatch. The whole record passes the secret check first, and a hit
    /// refuses the append as a failed append is refused (item 9).
    async fn record(
        &mut self,
        outcome: &str,
        error_class: Option<&str>,
        error_reason: Option<&str>,
    ) -> Result<(), RuntimeError> {
        if !recorded_error_is_listed(error_class, error_reason) {
            return Err(RuntimeError::Internal(format!(
                "{VERB}: a tool_called record names an unlisted error class or reason"
            )));
        }
        self.payload.outcome = outcome.to_string();
        self.payload.error_class = error_class.map(str::to_string);
        self.payload.error_reason = error_reason.map(str::to_string);
        let mut screened = json!(self.payload);
        // The tool name is screened as a tool reference, as the decision
        // event's is, so a plugin's repeated prefix is read per component.
        screened["tool"] = Value::Null;
        secret_gate::check_json_at(&screened, VERB, "tool_called")?;
        policy::check_tool_reference_at(&self.payload.tool, VERB)?;
        let mut event = khive_storage::Event::new(
            self.token.namespace().as_str(),
            VERB,
            EventKind::ToolCalled,
            SubstrateKind::Event,
            actor_label(self.token),
        )
        .with_payload(json!(self.payload));
        event.id = self.receipt_id;
        policy::append_event(self.rt, self.token, event).await
    }

    /// Report the call's receipt once the target ran (item 11): the event's
    /// id when its record was written, or `receipt: null` with an advisory
    /// naming the decision event when it was not. The advisory carries a
    /// fixed error kind, never the error's text.
    fn report_receipt(&self, recorded: &Result<(), RuntimeError>) {
        let receipt = match recorded {
            Ok(()) => OpReceipt::Written {
                kind: "tool_called",
                id: self.receipt_id.to_string(),
            },
            Err(error) => OpReceipt::Unrecorded {
                advisory: json!({
                    "code": "tool_called_record_failed",
                    "severity": "warning",
                    "component": "tool_called_event",
                    "reason": "append_failed",
                    "error_kind": failure_reason(error),
                    "decision_event_id": self.decision_event_id.to_string(),
                    "message": "the call ran and its outcome stands, but its tool_called event was not written; the decision event records the allow",
                }),
            },
        };
        op_receipt::report(receipt);
    }

    /// A refusal at step 3 or 4: recorded first, then returned with its
    /// receipt id. A refusal whose record cannot be written returns the
    /// store's error instead, since nothing was dispatched (item 11).
    async fn refuse(
        &mut self,
        class: &'static str,
        message: String,
        detail: Value,
    ) -> RuntimeError {
        if let Err(error) = self.record("refused", Some(class), None).await {
            return error;
        }
        RuntimeError::RefusedWithReceipt(Box::new(ReceiptRefusal {
            code: class,
            message: format!("{VERB} refused: {message} (receipt_id={})", self.receipt_id),
            receipt_id: self.receipt_id.to_string(),
            reason: message,
            detail,
        }))
    }

    /// The end of a dispatched call (item 6 step 5). The target's result and
    /// errors are returned unchanged, except that a refusal by the gate also
    /// carries the receipt id once its record is written. A record that fails
    /// after dispatch does not replace the target's answer.
    async fn finish(
        &mut self,
        outcome: Result<Value, RuntimeError>,
    ) -> Result<Value, RuntimeError> {
        match outcome {
            Ok(result) => {
                // The target already ran, so its result stands whether or not
                // its record is written; the receipt channel says which.
                let recorded = self.record("ok", None, None).await;
                self.report_receipt(&recorded);
                Ok(result)
            }
            Err(RuntimeError::PermissionDenied {
                verb,
                reason,
                receipt,
            }) => {
                if self
                    .record("refused", Some("permission_denied"), Some("gate_denied"))
                    .await
                    .is_err()
                {
                    return Err(RuntimeError::PermissionDenied {
                        verb,
                        reason,
                        receipt,
                    });
                }
                Err(RuntimeError::RefusedWithReceipt(Box::new(ReceiptRefusal {
                    code: "permission_denied",
                    message: format!(
                        "{VERB} refused: the gate denied {verb:?}: {reason} (receipt_id={})",
                        self.receipt_id
                    ),
                    receipt_id: self.receipt_id.to_string(),
                    reason,
                    detail: json!({
                        "verb": verb,
                        "audit_event_id": receipt.audit_event_id.map(|id| id.to_string()),
                        "audit_outcome": receipt.audit_outcome.wire_code(),
                    }),
                })))
            }
            Err(RuntimeError::GateUnavailable { verb, reason }) => {
                if self
                    .record(
                        "refused",
                        Some("gate_unavailable"),
                        Some("gate_unavailable"),
                    )
                    .await
                    .is_err()
                {
                    return Err(RuntimeError::GateUnavailable { verb, reason });
                }
                Err(RuntimeError::RefusedWithReceipt(Box::new(ReceiptRefusal {
                    code: "gate_unavailable",
                    message: format!(
                        "{VERB} refused: the gate could not decide {verb:?}: {reason} \
                         (receipt_id={})",
                        self.receipt_id
                    ),
                    receipt_id: self.receipt_id.to_string(),
                    reason,
                    detail: json!({"verb": verb}),
                })))
            }
            Err(error) => {
                let recorded = self
                    .record(
                        "failed",
                        Some("target_failed"),
                        Some(failure_reason(&error)),
                    )
                    .await;
                self.report_receipt(&recorded);
                Err(error)
            }
        }
    }
}

pub(crate) async fn call(
    rt: &KhiveRuntime,
    registry: &VerbRegistry,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    // Step 1: arguments (item 1). Nothing is recorded. The pack has already
    // refused any argument besides tool, args and namespace.
    let reference = req_str(&params, "tool")?;
    let args = match params.get("args") {
        None | Some(Value::Null) => json!({}),
        Some(args @ Value::Object(_)) => args.clone(),
        Some(_) => {
            return Err(RuntimeError::InvalidInput(format!(
                "{VERB}: args must be a JSON object"
            )))
        }
    };
    let actor = actor_label(token);
    // The target runs in the call's own namespace (item 5). The registry reads
    // a `namespace` inside `args` as the target's routing key, which would run
    // the target in another namespace under a decision made in this one.
    if let Some(nested) = args.get("namespace") {
        if nested.as_str() != Some(token.namespace().as_str()) {
            return Err(RuntimeError::InvalidInput(format!(
                "{VERB}: args.namespace must be absent or name this call's namespace {:?}; \
                 pass namespace beside tool to call in another namespace",
                token.namespace().as_str()
            )));
        }
    }

    // Step 2: the decision, recorded before anything runs.
    let entity = match resolve_tool(rt, token, &reference).await {
        Ok(entity) => Some(entity),
        Err(RuntimeError::NotFound(_)) => None,
        Err(error) => return Err(error),
    };
    let pin = entity.as_ref().map(RegistryPin::from_entity).transpose()?;
    let side_effect = entity
        .as_ref()
        .and_then(|entity| decision_side_effect(rt, entity));
    let name = entity
        .as_ref()
        .map_or_else(|| reference.clone(), |entity| entity.name.clone());
    let (decision, decision_event_id) = policy::decide_and_record(
        rt,
        DecisionInvocation {
            token,
            actor: &actor,
            tool: &name,
            registered: entity.is_some(),
            caller: DecisionCaller::ToolCall,
        },
        side_effect.as_deref(),
        pin.as_ref(),
    )
    .await?;
    if decision.decision != "allow" {
        return Err(decision_refusal(&name, decision, decision_event_id));
    }
    #[cfg(test)]
    if let Ok(barrier) = AFTER_DECISION.try_with(std::sync::Arc::clone) {
        barrier.wait().await;
    }

    let source = entity
        .as_ref()
        .and_then(|entity| prop_str(&props_json(entity), "source"));
    let mut call = Call {
        rt,
        token,
        receipt_id: Uuid::new_v4(),
        decision_event_id,
        payload: ToolCalledPayload {
            actor: actor.clone(),
            tool: name.clone(),
            registry_id: pin.as_ref().map(|pin| pin.registry_id().to_string()),
            source: source.clone(),
            target_verb: None,
            decision_source: decision.source.clone(),
            decision_id: decision
                .grant_id
                .clone()
                .or_else(|| decision.policy_id.clone()),
            uses_left: None,
            outcome: String::new(),
            error_class: None,
            error_reason: None,
        },
    };

    // Step 3: the source.
    let Some(entity) = entity.as_ref() else {
        return Err(call
            .refuse(
                "not_registered",
                format!("{name:?} is not registered, so it names nothing to run"),
                json!({"tool": name}),
            )
            .await);
    };
    let verb = match target(rt, registry, entity, source.as_deref()) {
        Target::Verb(verb) => verb,
        Target::Refused {
            class,
            message,
            detail,
        } => return Err(call.refuse(class, message, detail).await),
    };

    // Step 4: the use of a counted grant, spent before dispatch. A target that
    // decides a grant on its own name spends or refuses that grant itself, so
    // a use spent here would be charged twice or spent on a call the target
    // then refuses; such a target is refused before anything is spent.
    if decision.uses_left.is_some() && decides_its_own_grant(&verb) {
        return Err(call
            .refuse(
                "counted_grant_not_admitted",
                format!(
                    "{verb:?} decides its own grant, so a counted grant is not spent for it \
                     through {VERB}"
                ),
                json!({"tool": name, "verb": verb, "grant_id": decision.grant_id}),
            )
            .await);
    }
    if let (Some(_), Some(grant_id)) = (decision.uses_left, decision.grant_id.as_deref()) {
        let spend = match policy::spend_grant_use(
            rt,
            token.namespace().as_str(),
            grant_id,
            &actor,
            &name,
            pin.as_ref(),
        )
        .await
        {
            Ok(spend) => spend,
            Err(error) => {
                // The spend rolled back and nothing was dispatched. The call
                // records the failed spend and returns the store's error; a
                // record that cannot be written leaves the decision event as
                // the call's only record, with no receipt (items 9 and 11).
                let recorded = call
                    .record("failed", Some("spend_failed"), Some(failure_reason(&error)))
                    .await;
                if recorded.is_ok() {
                    call.report_receipt(&recorded);
                }
                return Err(error);
            }
        };
        match spend {
            GrantSpend::Consumed { uses_left } => call.payload.uses_left = Some(uses_left),
            GrantSpend::Uncounted => {}
            GrantSpend::NotLive => {
                return Err(call
                    .refuse(
                        "grant_spent",
                        format!(
                            "grant {grant_id} no longer allows {name:?}: its uses are spent, \
                             or it was revoked or expired after the decision"
                        ),
                        json!({"tool": name, "grant_id": grant_id}),
                    )
                    .await);
            }
        }
    }

    // Step 5: dispatch under the caller's identity, so the gate checks the
    // target verb exactly as it checks a direct call (item 5).
    call.payload.target_verb = Some(verb.clone());
    let outcome = registry
        .dispatch_with_identity(&verb, args, Some(RequestIdentity::from_token(token)))
        .await;
    call.finish(outcome).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use khive_runtime::Namespace;
    use khive_storage::types::PageRequest;
    use khive_storage::EventFilter;

    async fn recorded(rt: &KhiveRuntime, token: &NamespaceToken) -> Vec<khive_storage::Event> {
        rt.list_events(
            token,
            EventFilter {
                kinds: vec![EventKind::ToolCalled],
                ..EventFilter::default()
            },
            PageRequest {
                limit: 200,
                offset: 0,
            },
        )
        .await
        .expect("tool_called events")
        .items
    }

    #[tokio::test]
    async fn a_record_writes_only_a_listed_error_pair() {
        let rt = KhiveRuntime::memory().expect("memory runtime");
        let token = rt.authorize(Namespace::local()).expect("namespace token");
        let mut call = Call {
            rt: &rt,
            token: &token,
            receipt_id: Uuid::new_v4(),
            decision_event_id: Uuid::new_v4(),
            payload: ToolCalledPayload {
                actor: "agent:caller".into(),
                tool: "get".into(),
                registry_id: None,
                source: Some("khive:kg".into()),
                target_verb: Some("get".into()),
                decision_source: "default".into(),
                decision_id: None,
                uses_left: None,
                outcome: String::new(),
                error_class: None,
                error_reason: None,
            },
        };

        // Control: a reason taken from an error's text is refused, and
        // nothing is written.
        let body = RuntimeError::NotFound("quokka-sentinel-7731".into()).to_string();
        let refused = call
            .record("failed", Some("target_failed"), Some(&body))
            .await;
        assert!(
            matches!(refused, Err(RuntimeError::Internal(_))),
            "{refused:?}"
        );
        let refused = call.record("refused", Some("made_up_class"), None).await;
        assert!(matches!(refused, Err(RuntimeError::Internal(_))));
        let refused = call.record("refused", Some("grant_spent"), Some("x")).await;
        assert!(matches!(refused, Err(RuntimeError::Internal(_))));
        assert!(recorded(&rt, &token).await.is_empty());

        // Every listed pair is written, and is what the event carries.
        let mut written = 0;
        for (class, reasons) in RECORDED_ERRORS {
            let pairs: Vec<Option<&str>> = if reasons.is_empty() {
                vec![None]
            } else {
                reasons.iter().copied().map(Some).collect()
            };
            for reason in pairs {
                call.receipt_id = Uuid::new_v4();
                call.record("failed", Some(class), reason)
                    .await
                    .unwrap_or_else(|error| panic!("{class} {reason:?}: {error}"));
                written += 1;
            }
        }
        let events = recorded(&rt, &token).await;
        assert_eq!(events.len(), written);
        for event in events {
            let payload = event.payload;
            assert!(recorded_error_is_listed(
                payload["error_class"].as_str(),
                payload["error_reason"].as_str()
            ));
        }
    }

    #[test]
    fn every_failure_reason_is_listed_under_target_failed() {
        for error in [
            RuntimeError::InvalidInput("a".into()),
            RuntimeError::NotFound("b".into()),
            RuntimeError::Internal("c".into()),
        ] {
            let reason = failure_reason(&error);
            assert!(
                recorded_error_is_listed(Some("target_failed"), Some(reason)),
                "{reason}"
            );
        }
    }
}
