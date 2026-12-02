//! In-place source correction through the real dispatch, authorization and
//! storage paths.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use khive_gate::{classify_operation, Gate, GateDecision, GateError, GateRequest, OperationAccess};
use khive_pack_kg::KgPack;
use khive_pack_tool::ToolPack;
use khive_runtime::curation::EntityPatch;
use khive_runtime::{
    KhiveRuntime, Namespace, RequestIdentity, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{SqlStatement, SqlValue};
use khive_types::EventKind;
use serde_json::{json, Value};
use uuid::Uuid;

const REVIEWER: &str = "seat:reviewer";
const CORRECTOR: &str = "agent:corrector";
const VERB: &str = "tool.correct_source";

#[derive(Debug, Default)]
struct VerbGate {
    deny: AtomicBool,
    read_only: AtomicBool,
}

impl Gate for VerbGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb == VERB && self.deny.load(Ordering::SeqCst) {
            return Ok(GateDecision::deny("source correction denied"));
        }
        if self.read_only.load(Ordering::SeqCst)
            && classify_operation(&request.verb) != Some(OperationAccess::Read)
        {
            return Ok(GateDecision::deny("read-only deployment"));
        }
        Ok(GateDecision::allow())
    }
}

struct Fixture {
    rt: KhiveRuntime,
    registry: VerbRegistry,
}

fn identity(actor: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: "local".into(),
        actor_id: Some(actor.into()),
        ..Default::default()
    }
}

impl Fixture {
    fn new(gate: Option<Arc<dyn Gate>>) -> Self {
        let rt = KhiveRuntime::memory().unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(REVIEWER.into()));
        if let Some(gate) = gate {
            builder.with_gate(gate);
        }
        builder.register(KgPack::new(rt.clone()));
        builder.register(ToolPack::new(rt.clone()));
        let registry = builder.build().unwrap();
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        Self { rt, registry }
    }

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.registry
            .dispatch(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn correct(&self, args: Value) -> Result<Value, RuntimeError> {
        self.registry
            .dispatch_with_identity(VERB, args, Some(identity(CORRECTOR)))
            .await
    }

    async fn register(&self, namespace: &str, name: &str, source: &str) -> Uuid {
        self.call(
            "tool.register",
            json!({"namespace":namespace, "name":name, "kind":"skill", "source":source,
                "side_effect":"write", "description":"source correction witness"}),
        )
        .await["tool"]["full_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    async fn policy(&self, actor: &str, tool: &str, decision: &str) -> String {
        self.call(
            "tool.policy",
            json!({"actor":actor, "tool":tool, "decision":decision}),
        )
        .await["policy"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn grant(&self, tool: &str, actor: &str) -> String {
        let requested = self
            .call("tool.request", json!({"tool":tool, "actor":actor}))
            .await;
        let id = requested["request_id"].as_str().unwrap().to_owned();
        let granted = self.call("tool.grant", json!({"id":id})).await;
        assert_eq!(granted["grant"]["status"], "granted");
        id
    }

    async fn rows(&self, sql: &str, params: Vec<SqlValue>) -> Vec<khive_storage::SqlRow> {
        self.rt
            .sql()
            .reader()
            .await
            .unwrap()
            .query_all(SqlStatement::new(sql.to_owned(), params))
            .await
            .unwrap()
    }

    async fn policy_live(&self, id: &str) -> bool {
        let rows = self
            .rows(
                "SELECT deleted_at FROM tool_policy WHERE id = ?1",
                vec![SqlValue::Text(id.into())],
            )
            .await;
        assert_eq!(rows.len(), 1, "policy {id}");
        matches!(rows[0].get("deleted_at"), Some(SqlValue::Null) | None)
    }

    /// The rows a correction may change, and the events it or a decision
    /// receipt would append.
    async fn state(&self) -> Value {
        let mut state = serde_json::Map::new();
        for (name, sql) in [
            ("entities", "SELECT * FROM entities ORDER BY id"),
            ("tool_policy", "SELECT * FROM tool_policy ORDER BY id"),
            ("tool_grants", "SELECT * FROM tool_grants ORDER BY id"),
            (
                "events",
                "SELECT * FROM events WHERE kind IN ('tool_registration_changed', \
                 'tool_source_corrected', 'tool_check_decided') ORDER BY id",
            ),
        ] {
            state.insert(
                name.into(),
                serde_json::to_value(self.rows(sql, Vec::new()).await).unwrap(),
            );
        }
        Value::Object(state)
    }

    async fn events(&self, target: Uuid, kind: EventKind) -> Vec<khive_storage::Event> {
        let token = self.rt.authorize(Namespace::local()).unwrap();
        let page = self
            .rt
            .events(&token)
            .unwrap()
            .query_events(
                khive_storage::EventFilter {
                    target_id: Some(target),
                    kinds: vec![kind],
                    ..Default::default()
                },
                khive_storage::PageRequest {
                    limit: 100,
                    offset: 0,
                },
            )
            .await
            .unwrap();
        page.items
    }

    async fn describe(&self, name: &str) -> Value {
        self.call("tool.describe", json!({"tool":name})).await["tool"].clone()
    }

    async fn check(&self, actor: &str, tool: &str) -> Value {
        self.call("tool.check", json!({"actor":actor, "tool":tool}))
            .await
    }
}

/// The decision object an authorization refusal carries.
fn refused_decision(error: &RuntimeError) -> (String, String, String) {
    let RuntimeError::Khive(error) = error else {
        panic!("expected an authorization refusal, got {error:?}");
    };
    assert_eq!(
        error.kind(),
        khive_types::ErrorKind::Unauthorized,
        "{error}"
    );
    assert!(error.message().contains("tool.request"), "{error}");
    let details = error.details().expect("the refusal carries the decision");
    let field = |key: &str| details.get(key).expect(key).to_owned();
    (field("decision"), field("source"), field("id"))
}

fn invalid_input(error: RuntimeError) -> String {
    let RuntimeError::InvalidInput(reason) = error else {
        panic!("expected InvalidInput, got {error:?}");
    };
    reason
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn correct_source_moves_a_skill_and_keeps_its_identity() {
    let f = Fixture::new(None);
    let id = f.register("local", "moved-skill", "skills:old-dir").await;
    f.grant(VERB, CORRECTOR).await;
    let before = f.describe("moved-skill").await;

    let result = f
        .correct(json!({"tool":"moved-skill", "source":"skills:new-dir"}))
        .await
        .unwrap();
    assert_eq!(
        result,
        json!({
            "id": id, "full_id": id, "updated": true, "unchanged": false,
            "source_before": "skills:old-dir", "source_after": "skills:new-dir",
            "policies_retired": [], "grants_inactive": 0, "post_commit_degradations": [],
        })
    );
    let after = f.describe("moved-skill").await;
    assert_eq!(after["full_id"], id.to_string());
    assert_eq!(after["name"], "moved-skill");
    assert_eq!(after["kind"], "skill");
    assert_eq!(after["source"], "skills:new-dir");
    assert_eq!(after["created_at"], before["created_at"]);
    assert_eq!(
        after["properties"]["registered_at"],
        before["properties"]["registered_at"]
    );

    let corrected = f.events(id, EventKind::ToolSourceCorrected).await;
    assert_eq!(corrected.len(), 1);
    assert_eq!(corrected[0].verb, VERB);
    assert!(
        corrected[0].actor.contains("corrector"),
        "{}",
        corrected[0].actor
    );
    assert_eq!(
        corrected[0].payload,
        json!({
            "actor": corrected[0].actor, "id": id.to_string(),
            "source_before": "skills:old-dir", "source_after": "skills:new-dir",
            "policies_retired": [],
        })
    );
    let changed = f.events(id, EventKind::ToolRegistrationChanged).await;
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].verb, VERB);
    assert_ne!(
        changed[0].payload["digest_before"],
        changed[0].payload["digest_after"]
    );

    let state = f.state().await;
    let unchanged = f
        .correct(json!({"tool":id, "source":"skills:new-dir"}))
        .await
        .unwrap();
    assert_eq!(unchanged["unchanged"], true);
    assert_eq!(unchanged["updated"], false);
    assert_eq!(f.state().await, state, "an equal source writes nothing");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn correct_source_retires_exact_allows_and_strands_pinned_grants() {
    let f = Fixture::new(None);
    let id = f.register("local", "Pinned-Skill", "skills:old").await;
    let pinned = f.grant("Pinned-Skill", "agent:holder").await;
    assert_eq!(
        f.check("agent:holder", "Pinned-Skill").await["source"],
        "grant"
    );
    f.grant(VERB, CORRECTOR).await;
    let exact = f.policy("agent:user", "Pinned-Skill", "allow").await;
    let case_variant = f.policy("*", "pinned-skill", "allow").await;
    let kept = [
        f.policy("agent:asker", "Pinned-Skill", "ask").await,
        f.policy("agent:denied", "Pinned-Skill", "deny").await,
        f.policy("agent:prefix", "Pinned*", "allow").await,
        f.policy("agent:star", "*", "allow").await,
    ];

    let result = f
        .correct(json!({"tool":"Pinned-Skill", "source":"skills:new"}))
        .await
        .unwrap();
    assert_eq!(
        result["policies_retired"],
        json!([
            {"id": exact, "actor": "agent:user", "decision": "allow", "scope": null},
            {"id": case_variant, "actor": "*", "decision": "allow", "scope": null},
        ])
    );
    assert_eq!(result["grants_inactive"], 1);
    for retired in [&exact, &case_variant] {
        assert!(!f.policy_live(retired).await, "{retired}");
    }
    for live in &kept {
        assert!(f.policy_live(live).await, "{live}");
    }
    let corrected = f.events(id, EventKind::ToolSourceCorrected).await;
    assert_eq!(
        corrected[0].payload["policies_retired"],
        json!([exact, case_variant])
    );
    let grant = f
        .rows(
            "SELECT status FROM tool_grants WHERE id = ?1",
            vec![SqlValue::Text(pinned.clone())],
        )
        .await;
    assert_eq!(grant[0].text("status").unwrap(), "granted");
    let check = f.check("agent:holder", "Pinned-Skill").await;
    assert_ne!(check["grant_id"], pinned);
    assert_eq!(check["source"], "default", "{check}");
    assert_eq!(
        f.check("agent:user", "Pinned-Skill").await["source"],
        "default"
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn correct_source_refusals_change_nothing() {
    let gate = Arc::new(VerbGate::default());
    let f = Fixture::new(Some(gate.clone()));
    f.register("local", "refused-skill", "skills:old").await;
    let rule = f.policy("agent:user", "refused-skill", "allow").await;
    let args = json!({"tool":"refused-skill", "source":"skills:new"});

    // No grant on the verb: the default decision is returned.
    let state = f.state().await;
    let (decision, source, _) = refused_decision(&f.correct(args.clone()).await.unwrap_err());
    assert_eq!((decision.as_str(), source.as_str()), ("ask", "default"));
    assert_eq!(f.state().await, state);

    // An allow the caller could write for itself does not admit.
    let self_allow = f.policy(CORRECTOR, VERB, "allow").await;
    let state = f.state().await;
    let (decision, source, cited) = refused_decision(&f.correct(args.clone()).await.unwrap_err());
    assert_eq!((decision.as_str(), source.as_str()), ("allow", "policy"));
    assert_eq!(cited, self_allow);
    assert_eq!(f.state().await, state);
    f.call(
        "tool.policy_delete",
        json!({"actor":CORRECTOR, "tool":VERB}),
    )
    .await;

    f.grant(VERB, CORRECTOR).await;
    let stale = f.register("local", "retired-skill", "skills:old").await;
    f.call("tool.unregister", json!({"tool":stale})).await;
    let foreign = f.register("other", "foreign-skill", "skills:old").await;
    let token = f.rt.authorize(Namespace::local()).unwrap();
    let mut declared = Vec::new();
    for key in ["network", "executable_digest", "program"] {
        let name = format!("declares-{key}");
        let id = f.register("local", &name, "skills:old").await;
        let entity = f.rt.get_entity(&token, id).await.unwrap();
        let mut declaration = serde_json::Map::new();
        declaration.insert(key.into(), json!("declared"));
        f.rt.update_entity_if_unchanged(
            &token,
            &entity,
            EntityPatch {
                properties: Some(Value::Object(declaration)),
                ..Default::default()
            },
            &[],
        )
        .await
        .unwrap();
        declared.push((name, key));
    }

    gate.deny.store(true, Ordering::SeqCst);
    let state = f.state().await;
    assert!(matches!(
        f.correct(args.clone()).await.unwrap_err(),
        RuntimeError::PermissionDenied { .. }
    ));
    assert_eq!(f.state().await, state);
    gate.deny.store(false, Ordering::SeqCst);

    let mut refusals: Vec<(Value, &str)> = vec![
        (
            json!({"tool":"refused-skill", "source":"mcp:new"}),
            "from \"skills\" to \"mcp\"",
        ),
        (
            json!({"tool":"refused-skill", "source":"skills:new", "kind":"tool"}),
            "refused argument \"kind\"",
        ),
        (json!({"tool":stale, "source":"skills:new"}), "tool.restore"),
    ];
    for (name, key) in &declared {
        refusals.push((json!({"tool":name, "source":"skills:new"}), key));
    }
    for (args, named) in refusals {
        let state = f.state().await;
        let reason = invalid_input(f.correct(args.clone()).await.unwrap_err());
        assert!(reason.contains(named), "{args}: {reason}");
        assert_eq!(f.state().await, state, "{args}");
    }
    let state = f.state().await;
    assert!(matches!(
        f.correct(json!({"tool":foreign, "source":"skills:new"}))
            .await
            .unwrap_err(),
        RuntimeError::NotFound(_)
    ));
    assert_eq!(f.state().await, state);

    // The same call is admitted once the refused conditions are gone.
    let admitted = f.correct(args).await.unwrap();
    assert_eq!(admitted["source_after"], "skills:new");
    assert!(!f.policy_live(&rule).await);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn register_still_refuses_a_different_source_and_names_the_verb() {
    let f = Fixture::new(None);
    f.register("local", "registered-skill", "skills:old").await;
    let reason = invalid_input(
        f.registry
            .dispatch(
                "tool.register",
                json!({"name":"registered-skill", "kind":"skill", "source":"skills:new"}),
            )
            .await
            .unwrap_err(),
    );
    assert!(reason.contains("tool.correct_source"), "{reason}");
    assert_eq!(f.describe("registered-skill").await["source"], "skills:old");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn correct_source_catalog_dispatch_and_classification_agree() {
    let gate = Arc::new(VerbGate::default());
    let f = Fixture::new(Some(gate.clone()));
    assert_eq!(classify_operation(VERB), Some(OperationAccess::Write));
    let catalog = f.call("verbs", json!({"pack":"tool"})).await;
    let entries = catalog["verbs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["verb"] == VERB)
        .count();
    assert_eq!(entries, 1, "{catalog}");
    let handler = f
        .registry
        .all_verbs()
        .into_iter()
        .find(|handler| handler.name == VERB)
        .unwrap();
    let params: Vec<&str> = handler.params.iter().map(|param| param.name).collect();
    assert_eq!(params, ["tool", "source", "namespace"]);

    f.register("local", "gated-skill", "skills:old").await;
    f.grant(VERB, CORRECTOR).await;
    gate.read_only.store(true, Ordering::SeqCst);
    let state = f.state().await;
    assert!(matches!(
        f.correct(json!({"tool":"gated-skill", "source":"skills:new"}))
            .await
            .unwrap_err(),
        RuntimeError::PermissionDenied { .. }
    ));
    assert_eq!(f.state().await, state);
    gate.read_only.store(false, Ordering::SeqCst);
    let admitted = f
        .correct(json!({"tool":"gated-skill", "source":"skills:new"}))
        .await
        .unwrap();
    assert_eq!(admitted["updated"], true);
}
