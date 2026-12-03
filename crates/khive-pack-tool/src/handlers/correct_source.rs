//! In-place correction of one registry row's source (ADR-180 Amendment 13).

use super::unregister::resolve_owned;
use super::*;

const VERB: &str = "tool.correct_source";

/// Declarations that describe what runs at the stored source; a row carrying
/// one keeps its source, and a different source is a new registration.
const EXECUTION_DECLARATIONS: [&str; 3] = ["network", "executable_digest", "program"];

/// The text before the first `:`, or the whole value when it has none.
fn scheme(source: &str) -> &str {
    source.split_once(':').map_or(source, |(scheme, _)| scheme)
}

/// Admit the caller only on an active grant on `verb` itself, and return the
/// decision with the registration pin it was evaluated against.
///
/// The decision is the one `tool.check` computes for the caller and the verb's
/// name, without a decision receipt, so a refusal leaves the event log as it
/// was. Only an `allow` whose source is `grant` admits: an actor can write a
/// policy that allows itself, and a grant needs a second actor to decide it.
/// A counted grant that admits is spent later, inside the verb's own write
/// unit, so a call refused before that unit spends nothing.
pub(super) async fn require_verb_grant(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    verb: &str,
) -> Result<(Decision, Option<RegistryPin>), RuntimeError> {
    let actor = actor_label(token);
    // No call is described, so a grant bound to one call's arguments does
    // not admit (ADR-180 Amendment 14 item 3).
    let (_, registered, decision) =
        decision_for(rt, token, verb, &actor, None, Receipt::Skip).await?;
    if decision.decision == "allow" && decision.source == "grant" {
        let pin = if registered {
            Some(RegistryPin::from_entity(
                &resolve_tool(rt, token, verb).await?,
            )?)
        } else {
            None
        };
        return Ok((decision, pin));
    }
    let id = decision
        .grant_id
        .clone()
        .or_else(|| decision.policy_id.clone());
    let object = json!({"decision": decision.decision, "source": decision.source, "id": id});
    Err(RuntimeError::Khive(
        khive_types::KhiveError::unauthorized(format!(
            "{verb} requires an active grant on {verb} for the caller; decision {object}; request one with tool.request"
        ))
        .with_details(khive_types::Details::new_owned([
            ("decision", decision.decision),
            ("source", decision.source),
            ("id", id.unwrap_or_default()),
        ])),
    ))
}

fn source_corrected_event(
    token: &NamespaceToken,
    entity: &Entity,
    before: &str,
    after: &str,
    policies_retired: &[String],
) -> Result<khive_storage::Event, RuntimeError> {
    let event = khive_runtime::EventAttribution::from_token(token).stamp(
        khive_storage::Event::new(
            token.namespace().as_str(),
            VERB,
            khive_types::EventKind::ToolSourceCorrected,
            khive_types::SubstrateKind::Event,
            "",
        )
        .with_target(entity.id),
    );
    khive_runtime::secret_gate::check_at(&event.actor, VERB, "actor")?;
    let payload = khive_types::ToolSourceCorrectedPayload {
        actor: event.actor.clone(),
        id: entity.id.to_string(),
        source_before: before.to_string(),
        source_after: after.to_string(),
        policies_retired: policies_retired.to_vec(),
    };
    Ok(event.with_payload(json!(payload)))
}

pub(crate) async fn correct_source(
    rt: &KhiveRuntime,
    token: &NamespaceToken,
    params: Value,
) -> Result<Value, RuntimeError> {
    use khive_runtime::secret_gate::{mask_for_redaction_surface, RedactionSurface};

    let object = params
        .as_object()
        .ok_or_else(|| RuntimeError::InvalidInput("parameters must be an object".into()))?;
    if let Some(key) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "tool" | "source" | "namespace"))
    {
        let shown = mask_for_redaction_surface(RedactionSurface::GateProbe, key);
        let remedy = if key == "kind" {
            "; kind is immutable on an existing registration, so a different kind is registered under a new name"
        } else {
            ""
        };
        return Err(RuntimeError::InvalidInput(format!(
            "{VERB} accepts only tool, source and namespace; refused argument {shown:?}{remedy}"
        )));
    }
    let reference = req_str(&params, "tool")?;
    let source = req_str(&params, "source")?;
    opt_str(&params, "namespace")?;
    khive_runtime::secret_gate::check_at(&source, VERB, "source")?;
    let (decision, pin) = require_verb_grant(rt, token, VERB).await?;

    let entity = resolve_owned(rt, token, &reference).await?;
    let id = entity.id;
    if entity.deleted_at.is_some() {
        return Err(RuntimeError::InvalidInput(format!(
            "registry row {id} is retired; tool.restore gives it back before its source can be corrected"
        )));
    }
    let props = props_json(&entity);
    let before = prop_str(&props, "source").ok_or_else(|| {
        RuntimeError::InvalidInput(format!(
            "registry row {id} has no stored source to correct; register a definition with a source under a new name"
        ))
    })?;
    if before == source {
        return Ok(json!({
            "id": id, "full_id": id, "updated": false, "unchanged": true,
            "source_before": before, "source_after": source,
            "policies_retired": [], "grants_inactive": 0, "post_commit_degradations": [],
        }));
    }
    let (stored_scheme, passed_scheme) = (scheme(&before), scheme(&source));
    if stored_scheme != passed_scheme {
        return Err(RuntimeError::InvalidInput(format!(
            "cannot change the source scheme from {stored_scheme:?} to {passed_scheme:?}; register the new source under a new name"
        )));
    }
    if let Some(key) = EXECUTION_DECLARATIONS
        .into_iter()
        .find(|key| props.get(*key).is_some_and(|value| !value.is_null()))
    {
        return Err(RuntimeError::InvalidInput(format!(
            "registry row {id} declares {key}, which describes what runs at its stored source; register the new source under a new name"
        )));
    }

    let mut properties = serde_json::Map::new();
    properties.insert("source".into(), json!(source));
    let patch = EntityPatch {
        properties: Some(Value::Object(properties)),
        ..EntityPatch::default()
    };
    let digest_before = RegistryPin::from_entity(&entity)?
        .definition_digest()
        .to_string();
    let changed = registration_changed_event(token, &entity, &patch, VERB)?.ok_or_else(|| {
        RuntimeError::Internal("a changed source must change the registration digest".into())
    })?;
    let ns = token.namespace().as_str();
    let retired = policy::source_correction_policies(rt, ns, &entity.name).await?;
    let retired_ids: Vec<String> = retired.iter().map(|row| row.id.clone()).collect();
    let companions = policy::source_correction_statements(
        ns,
        &entity.name,
        &retired_ids,
        now_micros(),
        &actor_label(token),
    )?;
    let corrected = source_corrected_event(token, &entity, &before, &source, &retired_ids)?;
    #[cfg(test)]
    if let Ok((ready, resume)) = BEFORE_SOURCE_CORRECTION.try_with(Clone::clone) {
        ready.wait().await;
        resume.notified().await;
    }
    // A counted grant spends one use in this unit, so the use and the change
    // commit together or not at all (ADR-180 Amendment 13, Who is authorized).
    let report = match (decision.uses_left, decision.grant_id.as_deref()) {
        (Some(_), Some(grant_id)) => {
            let check = policy::grant_spend_check(
                ns,
                grant_id,
                &actor_label(token),
                VERB,
                pin.as_ref(),
                None,
            );
            let (_, report, _) = rt
                .update_entity_if_unchanged_with_unit_check(
                    token,
                    &entity,
                    patch,
                    &[],
                    vec![changed, corrected],
                    companions,
                    check,
                )
                .await?;
            report
        }
        _ => {
            let (_, report) = rt
                .update_entity_if_unchanged_with_unit_writes(
                    token,
                    &entity,
                    patch,
                    &[],
                    vec![changed, corrected],
                    companions,
                )
                .await?;
            report
        }
    };

    let mut degradations: Vec<Value> = report
        .post_commit_degradations
        .iter()
        .map(|degradation| json!(degradation))
        .collect();
    degradations.extend(report.indexing.unfinished.iter().map(
        |failure| json!({"stage": "entity_index_unfinished", "error": json!(failure).to_string()}),
    ));
    // The correction has committed; a failed count is reported, never raised.
    let grants_inactive = match policy::granted_on_digest(rt, ns, id, &digest_before).await {
        Ok(count) => json!(count),
        Err(error) => {
            degradations
                .push(json!({"stage": "grants_inactive_count", "error": error.to_string()}));
            Value::Null
        }
    };
    Ok(json!({
        "id": id, "full_id": id, "updated": true, "unchanged": false,
        "source_before": before, "source_after": source,
        // Policy rows carry no scope column; scope is reported as null.
        "policies_retired": retired.iter().map(|row| json!({
            "id": row.id, "actor": row.actor, "decision": row.decision, "scope": Value::Null,
        })).collect::<Vec<_>>(),
        "grants_inactive": grants_inactive,
        "post_commit_degradations": degradations,
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use khive_pack_kg::KgPack;
    use khive_runtime::{KhiveRuntime, RequestIdentity, RuntimeError, VerbRegistry};
    use serde_json::{json, Value};

    const CORRECTOR: &str = "agent:corrector";

    fn corrector() -> RequestIdentity {
        RequestIdentity {
            namespace: "local".into(),
            actor_id: Some(CORRECTOR.into()),
            ..Default::default()
        }
    }

    async fn fixture() -> VerbRegistry {
        fixture_with_uses(None).await.0
    }

    /// The fixture with the corrector's grant on the verb counted when `uses`
    /// is set, and that grant's id.
    async fn fixture_with_uses(uses: Option<u32>) -> (VerbRegistry, String) {
        let rt = KhiveRuntime::memory().unwrap();
        let mut builder = khive_runtime::VerbRegistryBuilder::new();
        builder.with_actor_id(Some("seat:reviewer".into()));
        builder.register(KgPack::new(rt.clone()));
        builder.register(crate::ToolPack::new(rt.clone()));
        let registry = builder.build().unwrap();
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        registry
            .dispatch(
                "tool.register",
                json!({"name":"raced-skill", "kind":"skill", "source":"skills:first", "side_effect":"write"}),
            )
            .await
            .unwrap();
        let requested = registry
            .dispatch(
                "tool.request",
                json!({"tool":"tool.correct_source", "actor":CORRECTOR}),
            )
            .await
            .unwrap();
        let grant = requested["request_id"].as_str().unwrap().to_owned();
        let mut decided = json!({ "id": grant });
        if let Some(uses) = uses {
            decided["uses"] = json!(uses);
        }
        registry.dispatch("tool.grant", decided).await.unwrap();
        (registry, grant)
    }

    async fn uses_left(registry: &VerbRegistry, grant: &str) -> Value {
        let listed = registry.dispatch("tool.requests", json!({})).await.unwrap();
        listed["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == grant)
            .expect("the grant row")["uses_left"]
            .clone()
    }

    async fn correct(registry: &VerbRegistry, source: &str) -> Result<Value, RuntimeError> {
        registry
            .dispatch_with_identity(
                "tool.correct_source",
                json!({"tool":"raced-skill", "source":source}),
                Some(corrector()),
            )
            .await
    }

    async fn allow(registry: &VerbRegistry, actor: &str) -> String {
        registry
            .dispatch(
                "tool.policy",
                json!({"actor":actor, "tool":"raced-skill", "decision":"allow"}),
            )
            .await
            .unwrap()["policy"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn live(registry: &VerbRegistry, policy_id: &str) -> bool {
        let listed = registry
            .dispatch("tool.policies", json!({"policy_id":policy_id}))
            .await
            .unwrap();
        let rows = listed["policies"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{listed}");
        rows[0]["deleted_at"].is_null()
    }

    async fn stored_source(registry: &VerbRegistry) -> Value {
        registry
            .dispatch("tool.describe", json!({"tool":"raced-skill"}))
            .await
            .unwrap()["tool"]["source"]
            .clone()
    }

    /// Pause one correction after it read the row and its rules, run `between`,
    /// then let the paused correction try to commit.
    async fn paused_correction<F>(
        registry: &VerbRegistry,
        between: F,
    ) -> Result<Value, RuntimeError>
    where
        F: std::future::Future<Output = ()>,
    {
        let ready = Arc::new(tokio::sync::Barrier::new(2));
        let resume = Arc::new(tokio::sync::Notify::new());
        let paused = super::super::BEFORE_SOURCE_CORRECTION.scope(
            (Arc::clone(&ready), Arc::clone(&resume)),
            correct(registry, "skills:prepared"),
        );
        let other = async {
            ready.wait().await;
            between.await;
            resume.notify_one();
        };
        let (outcome, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            tokio::join!(paused, other)
        })
        .await
        .expect("the paused correction and the intervening write settle");
        outcome
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn a_correction_prepared_against_a_changed_row_retires_nothing() {
        let registry = fixture().await;
        let mut late = String::new();
        let outcome = paused_correction(&registry, async {
            let first = correct(&registry, "skills:winner").await.unwrap();
            assert_eq!(first["updated"], true);
            late = allow(&registry, "agent:late").await;
        })
        .await;
        let refusal = outcome.expect_err("the prepared row is stale");
        assert!(matches!(refusal, RuntimeError::Khive(_)), "{refusal:?}");
        assert!(
            refusal.to_string().contains("changed concurrently"),
            "{refusal}"
        );
        assert_eq!(stored_source(&registry).await, "skills:winner");
        assert!(
            live(&registry, &late).await,
            "a refused correction retires no rule"
        );
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn a_rule_written_after_the_read_refuses_the_correction() {
        let registry = fixture().await;
        let listed = allow(&registry, "agent:listed").await;
        let mut late = String::new();
        let outcome = paused_correction(&registry, async {
            late = allow(&registry, "agent:late").await;
        })
        .await;
        let refusal = outcome.expect_err("an unlisted live allow refuses the unit");
        assert!(
            refusal
                .to_string()
                .contains("tool-correct-source-unlisted-policies"),
            "{refusal}"
        );
        assert_eq!(stored_source(&registry).await, "skills:first");
        assert!(
            live(&registry, &listed).await,
            "the listed retirement rolled back"
        );
        assert!(live(&registry, &late).await);
        let retry = correct(&registry, "skills:prepared").await.unwrap();
        let mut retired: Vec<&str> = retry["policies_retired"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect();
        retired.sort_unstable();
        let mut expected = vec![listed.as_str(), late.as_str()];
        expected.sort_unstable();
        assert_eq!(retired, expected);
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn a_correction_refused_after_the_decision_spends_no_use() {
        let (registry, grant) = fixture_with_uses(Some(2)).await;
        let outcome = paused_correction(&registry, async {
            let first = correct(&registry, "skills:winner").await.unwrap();
            assert_eq!(first["updated"], true);
        })
        .await;
        let refusal = outcome.expect_err("the prepared row is stale");
        assert!(
            refusal.to_string().contains("changed concurrently"),
            "{refusal}"
        );
        assert_eq!(stored_source(&registry).await, "skills:winner");
        assert_eq!(
            uses_left(&registry, &grant).await,
            1,
            "only the correction that committed spent a use"
        );
    }

    #[tokio::test]
    #[serial_test::serial(config_ledger)]
    async fn a_grant_revoked_after_the_decision_refuses_the_correction_as_spent() {
        let (registry, grant) = fixture_with_uses(Some(1)).await;
        let listed = allow(&registry, "agent:listed").await;
        let outcome = paused_correction(&registry, async {
            registry
                .dispatch("tool.revoke", json!({ "id": grant }))
                .await
                .unwrap();
        })
        .await;
        let refusal = outcome.expect_err("the grant is not live inside the unit");
        let message = refusal.to_string();
        assert!(
            message.contains("grant_spent") && message.contains(&grant),
            "{message}"
        );
        assert_eq!(stored_source(&registry).await, "skills:first");
        assert!(
            live(&registry, &listed).await,
            "the policy retirement rolled back with the refused unit"
        );
        assert_eq!(uses_left(&registry, &grant).await, 1);
    }
}
