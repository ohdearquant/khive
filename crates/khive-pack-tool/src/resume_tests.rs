//! `tool.call(request_id)` runs the call a granted request holds, at most
//! once (ADR-180 Amendment 14 item 4: acceptance 5, 6, 7, 10 and 12, and the
//! resume clauses of 11 and 13).

use khive_pack_kg::KgPack;
use khive_runtime::VerbRegistryBuilder;
use khive_storage::{SqlStatement, SqlValue};

use super::call::STOP_AFTER_CONSUME;
use super::*;
use crate::policy::{ConsumeFault, CONSUME_FAULT};

const CALLER: &str = "agent:caller";

/// A `create` call whose arguments the entity it makes carries, so the
/// entity shows the call that ran.
fn marker(name: &str) -> Value {
    json!({"kind": "concept", "name": name, "description": format!("stored call {name}")})
}

fn identity(actor: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: "local".into(),
        actor_id: Some(actor.into()),
        ..Default::default()
    }
}

/// The class, receipt id and detail of a recorded refusal.
fn receipt_of(error: &RuntimeError) -> (String, String, Value) {
    let RuntimeError::RefusedWithReceipt(refusal) = error.refusal_source() else {
        panic!("a recorded refusal carries its receipt: {error:?}");
    };
    (
        refusal.code.to_string(),
        refusal.receipt_id.clone(),
        refusal.detail.clone(),
    )
}

/// The decision a step 2 refusal of a direct call carries: decision, source.
fn decision_of(error: &RuntimeError) -> (String, String) {
    let RuntimeError::Khive(error) = error.refusal_source() else {
        panic!("a decision refusal is a domain error: {error:?}");
    };
    let details = error.details().expect("decision details");
    let field = |key: &str| details.get(key).unwrap_or_default().to_string();
    (field("decision"), field("source"))
}

struct Fixture {
    rt: KhiveRuntime,
    registry: VerbRegistry,
}

impl Fixture {
    async fn new() -> Self {
        let rt = KhiveRuntime::memory().expect("memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("agent:approver".into()));
        builder.register(KgPack::new(rt.clone()));
        builder.register(crate::ToolPack::new(rt.clone()));
        let registry = builder.build().expect("registry builds");
        registry.apply_schema_plans(rt.backend());
        rt.install_edge_rules(registry.all_edge_rules());
        let f = Self { rt, registry };
        f.call(
            "tool.register",
            json!({"name": "create", "source": "khive:kg", "side_effect": "write",
                   "trust": "first_party"}),
        )
        .await;
        f
    }

    /// A call by the approver, which must succeed.
    async fn call(&self, verb: &str, args: Value) -> Value {
        self.try_call(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn try_call(&self, verb: &str, args: Value) -> Result<Value, RuntimeError> {
        self.registry.dispatch(verb, args).await
    }

    async fn resume_as(&self, actor: &str, id: &str) -> Result<Value, RuntimeError> {
        self.registry
            .dispatch_with_identity(
                "tool.call",
                json!({ "request_id": id }),
                Some(identity(actor)),
            )
            .await
    }

    async fn resume(&self, id: &str) -> Result<Value, RuntimeError> {
        self.resume_as(CALLER, id).await
    }

    async fn direct(&self, tool: &str, args: Value) -> Result<Value, RuntimeError> {
        self.registry
            .dispatch_with_identity(
                "tool.call",
                json!({"tool": tool, "args": args}),
                Some(identity(CALLER)),
            )
            .await
    }

    /// A request for the caller holding `args`, not yet decided.
    async fn held(&self, tool: &str, args: Value) -> String {
        self.call(
            "tool.request",
            json!({"tool": tool, "actor": CALLER, "args": args}),
        )
        .await["request_id"]
            .as_str()
            .expect("request id")
            .to_string()
    }

    async fn grant(&self, id: &str, uses: Option<u32>) {
        let mut params = json!({ "id": id });
        if let Some(uses) = uses {
            params["uses"] = json!(uses);
        }
        self.call("tool.grant", params).await;
    }

    /// A granted request holding `args`.
    async fn granted(&self, tool: &str, args: Value, uses: Option<u32>) -> String {
        let id = self.held(tool, args).await;
        self.grant(&id, uses).await;
        id
    }

    async fn row(&self, id: &str) -> Value {
        self.call("tool.requests", json!({})).await["requests"]
            .as_array()
            .expect("request rows")
            .iter()
            .find(|row| row["id"] == id)
            .unwrap_or_else(|| panic!("no request row {id}"))
            .clone()
    }

    async fn called(&self) -> Vec<Value> {
        self.call(
            "list",
            json!({"kind": "event", "event_kinds": ["tool_called"], "limit": 200}),
        )
        .await["items"]
            .as_array()
            .expect("event items")
            .clone()
    }

    async fn get(&self, id: &str) -> Result<Value, RuntimeError> {
        self.try_call("get", json!({ "id": id })).await
    }

    /// Calls that reached their target, for `tool`.
    async fn dispatched(&self, tool: &str) -> usize {
        self.called()
            .await
            .iter()
            .filter(|event| {
                event["payload"]["tool"] == tool && !event["payload"]["target_verb"].is_null()
            })
            .count()
    }

    /// Entities the marker calls made with this name.
    async fn made(&self, name: &str) -> Vec<Value> {
        self.call("list", json!({"kind": "concept", "limit": 200}))
            .await["items"]
            .as_array()
            .expect("concepts")
            .iter()
            .filter(|item| item["name"] == name)
            .cloned()
            .collect()
    }

    async fn sql(&self, sql: &str, id: &str) {
        let mut writer = self.rt.sql().writer().await.expect("writer");
        writer
            .execute(SqlStatement {
                sql: sql.into(),
                params: vec![SqlValue::Text(id.to_string())],
                label: Some("resume_test".into()),
            })
            .await
            .expect("test write");
    }
}

#[tokio::test]
async fn a_resume_runs_the_approved_call_once_and_names_it_in_its_receipt() {
    let f = Fixture::new().await;
    // Of two concurrent resumes, one runs. The grant counts two uses, so only
    // the consumed row stops the second.
    let raced = f.granted("create", marker("held-race"), Some(2)).await;
    let (first, second) = tokio::join!(f.resume(&raced), f.resume(&raced));
    let refused = match (first, second) {
        (Ok(_), Err(error)) | (Err(error), Ok(_)) => error,
        other => panic!("exactly one resume runs: {other:?}"),
    };
    assert_eq!(receipt_of(&refused).0, "call_already_run", "{refused}");
    assert_eq!(f.dispatched("create").await, 1);
    assert_eq!(f.made("held-race").await.len(), 1);

    let args = marker("held-once");
    let id = f.held("create", args.clone()).await;
    f.grant(&id, None).await;
    // A grant retried on the granted row is refused and leaves it as it was.
    assert!(f.try_call("tool.grant", json!({ "id": id })).await.is_err());

    let result = f.resume(&id).await.expect("the stored call runs");
    assert!(result.to_string().contains("held-once"), "{result}");
    let made = f.made("held-once").await;
    assert_eq!(made.len(), 1, "{made:?}");
    assert!(
        made[0].to_string().contains("stored call held-once"),
        "the stored arguments are what ran: {}",
        made[0]
    );

    let called: Vec<Value> = f
        .called()
        .await
        .into_iter()
        .filter(|event| event["payload"]["request_id"] == id.as_str())
        .collect();
    assert_eq!(called.len(), 1, "{called:?}");
    let receipt = called[0]["id"].as_str().expect("receipt id").to_string();
    let event = f.get(&receipt).await.expect("the receipt is an event");
    let payload = &event["payload"];
    assert_eq!(payload["outcome"], "ok", "{payload}");
    assert_eq!(payload["request_id"], id.as_str(), "{payload}");
    assert_eq!(payload["resumed"], true, "{payload}");
    assert_eq!(payload["decision_source"], "request", "{payload}");
    assert_eq!(payload["decision_id"], id.as_str(), "{payload}");
    assert_eq!(
        payload["args_digest"],
        policy::args_digest(&args).unwrap(),
        "{payload}"
    );
    let row = f.row(&id).await;
    assert_eq!(row["call_receipt_id"], receipt.as_str(), "{row}");
    assert!(!row["call_consumed_at"].is_null(), "{row}");

    // A second resume names the run that consumed the row.
    let error = f.resume(&id).await.unwrap_err();
    let (code, _, detail) = receipt_of(&error);
    assert_eq!(code, "call_already_run", "{error}");
    assert_eq!(detail["call_receipt_id"], receipt.as_str(), "{error}");
    assert!(error.to_string().contains(&receipt), "{error}");
    assert_eq!(f.dispatched("create").await, 2);
}

#[tokio::test]
async fn a_resume_is_refused_unless_the_rows_grant_allows_its_actor_now() {
    let f = Fixture::new().await;
    let refused = |error: &RuntimeError| -> (String, Value) {
        let (code, _, detail) = receipt_of(error);
        (code, detail)
    };

    // The revoked arm first, so a resume that skips the grant fails here.
    let revoked = f.granted("create", marker("held-revoked"), None).await;
    f.call("tool.revoke", json!({ "id": revoked })).await;
    let other = f.granted("create", marker("held-other"), None).await;
    let expired = f.granted("create", marker("held-expired"), None).await;
    f.sql(
        "UPDATE tool_grants SET expires_at = 1 WHERE id = ?1",
        &expired,
    )
    .await;
    let requested = f.held("create", marker("held-requested")).await;
    let repinned = f.granted("create", marker("held-repinned"), None).await;

    let cases = [
        (revoked.as_str(), CALLER, "revoked"),
        (other.as_str(), "agent:someone-else", "granted"),
        (expired.as_str(), CALLER, "granted"),
        (requested.as_str(), CALLER, "requested"),
    ];
    for (id, actor, status) in cases {
        let error = f.resume_as(actor, id).await.unwrap_err();
        let (code, detail) = refused(&error);
        assert_eq!(code, "grant_not_live", "{id}: {error}");
        assert_eq!(detail["request_id"], id, "{error}");
        assert_eq!(detail["status"], status, "{error}");
        assert!(error.to_string().contains(id), "{error}");
        assert!(f.row(id).await["call_consumed_at"].is_null(), "{id}");
    }

    // A registry change re-pins the tool, so the grant made before it is not
    // live for the stored call.
    f.call(
        "tool.register",
        json!({"name": "create", "trust": "marketplace"}),
    )
    .await;
    let error = f.resume(&repinned).await.unwrap_err();
    assert_eq!(refused(&error).0, "grant_not_live", "{error}");
    assert!(f.row(&repinned).await["call_consumed_at"].is_null());

    assert_eq!(f.dispatched("create").await, 0);
    for name in [
        "held-revoked",
        "held-other",
        "held-expired",
        "held-requested",
        "held-repinned",
    ] {
        assert!(f.made(name).await.is_empty(), "{name}");
    }
}

#[tokio::test]
async fn a_resume_stopped_between_its_commit_and_its_dispatch_stays_consumed() {
    let f = Fixture::new().await;
    let id = f.granted("create", marker("held-stopped"), Some(3)).await;
    let error = STOP_AFTER_CONSUME
        .scope(true, f.resume(&id))
        .await
        .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::Internal(_)),
        "{error:?}"
    );
    let row = f.row(&id).await;
    assert!(!row["call_consumed_at"].is_null(), "{row}");
    let receipt = row["call_receipt_id"].as_str().expect("call receipt id");
    assert!(
        f.get(receipt).await.is_err(),
        "the receipt names an event that was never written"
    );
    assert_eq!(f.dispatched("create").await, 0);
    assert!(f.made("held-stopped").await.is_empty());

    // The grant still has uses, and the call is never run again.
    let error = f.resume(&id).await.unwrap_err();
    let (code, _, detail) = receipt_of(&error);
    assert_eq!(code, "call_already_run", "{error}");
    assert_eq!(detail["call_receipt_id"], receipt, "{error}");
    assert_eq!(f.dispatched("create").await, 0);
    assert!(f.made("held-stopped").await.is_empty());
}

#[tokio::test]
async fn a_resume_spends_the_use_and_consumes_the_call_together_or_not_at_all() {
    let f = Fixture::new().await;
    let args = marker("held-together");
    let id = f.granted("create", args.clone(), Some(1)).await;

    // A failure between the two writes leaves neither.
    let error = CONSUME_FAULT
        .scope(ConsumeFault::BetweenWrites, f.resume(&id))
        .await
        .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::Internal(_)),
        "{error:?}"
    );
    let row = f.row(&id).await;
    assert!(row["call_consumed_at"].is_null(), "{row}");
    assert_eq!(row["uses_left"], 1, "{row}");
    assert_eq!(f.dispatched("create").await, 0);

    // Both, in one unit.
    f.resume(&id).await.expect("the stored call runs");
    let row = f.row(&id).await;
    assert!(!row["call_consumed_at"].is_null(), "{row}");
    assert_eq!(row["uses_left"], 0, "{row}");
    let called = f.called().await;
    let ran = called
        .iter()
        .find(|event| event["payload"]["outcome"] == "ok")
        .expect("the run is recorded");
    assert_eq!(ran["payload"]["uses_left"], 0, "{ran}");

    // The following direct call with the same arguments is decided without
    // that grant.
    let error = f.direct("create", args).await.unwrap_err();
    assert_eq!(
        decision_of(&error),
        ("ask".to_string(), "default".to_string())
    );
    assert_eq!(f.dispatched("create").await, 1);
}

#[tokio::test]
async fn a_resume_after_a_direct_call_spent_the_default_use_is_refused() {
    let f = Fixture::new().await;
    let args = marker("held-spent");
    let id = f.granted("create", args.clone(), None).await;
    f.direct("create", args)
        .await
        .expect("the direct call runs under the grant");
    let error = f.resume(&id).await.unwrap_err();
    let (code, _, detail) = receipt_of(&error);
    assert_eq!(code, "grant_not_live", "{error}");
    assert_eq!(detail["status"], "granted", "{error}");
    assert!(f.row(&id).await["call_consumed_at"].is_null());
    assert_eq!(f.dispatched("create").await, 1);
    assert_eq!(f.made("held-spent").await.len(), 1);
}

#[tokio::test]
async fn every_refused_resume_is_recorded_except_an_unknown_id() {
    let f = Fixture::new().await;
    f.call(
        "tool.register",
        json!({"name": "remote-op", "source": "mcp:unmounted", "side_effect": "write"}),
    )
    .await;

    // The grant_not_live arm first, so a refusal that skips its record
    // fails here.
    let revoked = f.granted("create", marker("held-revoked"), None).await;
    f.call("tool.revoke", json!({ "id": revoked })).await;
    let not_live = f.resume(&revoked).await.unwrap_err();

    let unbound = f
        .call("tool.request", json!({"tool": "create", "actor": CALLER}))
        .await["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    f.grant(&unbound, None).await;
    let no_call = f.resume(&unbound).await.unwrap_err();

    let unmounted = f.granted("remote-op", json!({"value": 1}), None).await;
    let no_mount = f.resume(&unmounted).await.unwrap_err();

    let ran = f.granted("create", marker("held-ran"), None).await;
    f.resume(&ran).await.expect("the first resume runs");
    let first_run = f.row(&ran).await["call_receipt_id"]
        .as_str()
        .expect("call receipt id")
        .to_string();
    let again = f.resume(&ran).await.unwrap_err();

    for (error, id, class) in [
        (&not_live, &revoked, "grant_not_live"),
        (&no_call, &unbound, "no_stored_call"),
        (&no_mount, &unmounted, "mount_not_configured"),
        (&again, &ran, "call_already_run"),
    ] {
        let (code, receipt, _) = receipt_of(error);
        assert_eq!(code, class, "{error}");
        let event = f
            .get(&receipt)
            .await
            .unwrap_or_else(|missing| panic!("{class} is recorded: {missing}"));
        let payload = &event["payload"];
        assert_eq!(payload["outcome"], "refused", "{payload}");
        assert_eq!(payload["request_id"], id.as_str(), "{payload}");
        assert_eq!(payload["resumed"], true, "{payload}");
        assert_eq!(payload["error_class"], class, "{payload}");
        assert!(payload["target_verb"].is_null(), "{payload}");
    }
    assert_eq!(receipt_of(&again).2["call_receipt_id"], first_run.as_str());

    // An id that names no row is refused and recorded nowhere.
    let before = f.called().await.len();
    let unknown = uuid::Uuid::new_v4().to_string();
    let error = f.resume(&unknown).await.unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::NotFound(_)),
        "{error:?}"
    );
    assert_eq!(f.called().await.len(), before);

    // A failure in the unit's commit refuses the resume, and nothing runs.
    let failing = f.granted("create", marker("held-uncommitted"), None).await;
    let error = CONSUME_FAULT
        .scope(ConsumeFault::AtCommit, f.resume(&failing))
        .await
        .unwrap_err();
    assert!(
        matches!(error.refusal_source(), RuntimeError::Internal(_)),
        "{error:?}"
    );
    let row = f.row(&failing).await;
    assert!(row["call_consumed_at"].is_null(), "{row}");
    assert_eq!(row["uses_left"], 1, "{row}");
    assert!(f.made("held-uncommitted").await.is_empty());
    assert_eq!(f.dispatched("create").await, 1);
}

#[tokio::test]
async fn a_deny_written_after_a_bound_grant_stops_a_resume_only_once_the_grant_is_revoked() {
    let f = Fixture::new().await;
    // `list` is registered as a write so the decision consults the grant; a
    // repeated list runs the same call twice without a name clash.
    f.call(
        "tool.register",
        json!({"name": "list", "source": "khive:kg", "side_effect": "write"}),
    )
    .await;
    let args = json!({"kind": "concept", "limit": 1});
    let id = f.granted("list", args.clone(), Some(2)).await;
    f.call(
        "tool.policy",
        json!({"actor": CALLER, "tool": "list", "decision": "deny"}),
    )
    .await;
    f.direct("list", args.clone())
        .await
        .expect("the direct call runs under the grant");
    f.resume(&id)
        .await
        .expect("the resume runs under the grant");
    assert_eq!(f.dispatched("list").await, 2);

    let revoked = f.granted("list", args.clone(), Some(2)).await;
    f.call("tool.revoke", json!({ "id": revoked })).await;
    let error = f.resume(&revoked).await.unwrap_err();
    assert_eq!(receipt_of(&error).0, "grant_not_live", "{error}");
    let error = f.direct("list", args).await.unwrap_err();
    assert_eq!(
        decision_of(&error),
        ("deny".to_string(), "policy".to_string())
    );
    assert_eq!(f.dispatched("list").await, 2);
}
