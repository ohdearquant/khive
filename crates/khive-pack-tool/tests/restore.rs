//! Restoring a retired registry row through the real dispatch, authorization
//! and storage paths.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

use khive_gate::{classify_operation, Gate, GateDecision, GateError, GateRequest, OperationAccess};
use khive_pack_kg::KgPack;
use khive_pack_tool::{policy::grant_is_active_on, RegistryPin, ToolPack};
use khive_runtime::pack::PackRuntime;
use khive_runtime::{
    KhiveRuntime, Namespace, NamespaceToken, RequestIdentity, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_storage::{Entity, SqlRow, SqlStatement, SqlValue};
use khive_types::EventKind;
use serde_json::{json, Value};
use uuid::Uuid;

const REVIEWER: &str = "seat:reviewer";
const RESTORER: &str = "agent:restorer";
const VERB: &str = "tool.restore";
// The restore cutoff statement, read here because the clock tests import this module by glob.
const RESTORE_CUTOFF_SQL: &str = include_str!("../sql/restore-grant-cutoff.sql");

#[derive(Debug, Default)]
struct ReadOnlyGate {
    read_only: AtomicBool,
}

impl Gate for ReadOnlyGate {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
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

fn identity(namespace: &str, actor: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.into(),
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

    fn token(&self, namespace: &str) -> NamespaceToken {
        self.rt
            .authorize(Namespace::parse(namespace).unwrap())
            .unwrap()
    }

    async fn call(&self, verb: &str, args: Value) -> Value {
        self.registry
            .dispatch(verb, args)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn call_for(&self, token: &NamespaceToken, verb: &str, args: Value) -> Value {
        ToolPack::new(self.rt.clone())
            .dispatch(verb, args, &self.registry, token)
            .await
            .unwrap_or_else(|error| panic!("{verb}: {error}"))
    }

    async fn restore(&self, namespace: &str, args: Value) -> Result<Value, RuntimeError> {
        self.registry
            .dispatch_with_identity(VERB, args, Some(identity(namespace, RESTORER)))
            .await
    }

    async fn register(&self, namespace: &str, name: &str) -> Uuid {
        self.call(
            "tool.register",
            json!({"namespace":namespace, "name":name, "kind":"skill", "source":"skills:dir",
                "side_effect":"write", "description":"restore witness"}),
        )
        .await["tool"]["full_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    async fn unregister(&self, namespace: &str, id: Uuid) {
        let receipt = self
            .call("tool.unregister", json!({"namespace":namespace, "tool":id}))
            .await;
        assert_eq!(receipt["retired"], true, "{receipt}");
    }

    async fn policy(&self, namespace: &str, actor: &str, tool: &str, decision: &str) -> String {
        self.call(
            "tool.policy",
            json!({"namespace":namespace, "actor":actor, "tool":tool, "decision":decision}),
        )
        .await["policy"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn grant(&self, namespace: &str, tool: &str, actor: &str) -> String {
        let requested = self
            .call(
                "tool.request",
                json!({"namespace":namespace, "tool":tool, "actor":actor}),
            )
            .await;
        let id = requested["request_id"].as_str().unwrap().to_owned();
        let granted = self
            .call("tool.grant", json!({"namespace":namespace, "id":id}))
            .await;
        assert_eq!(granted["grant"]["status"], "granted");
        id
    }

    async fn write(&self, sql: impl Into<String>, params: Vec<SqlValue>) {
        self.rt
            .sql()
            .writer()
            .await
            .unwrap()
            .execute(SqlStatement::new(sql.into(), params))
            .await
            .unwrap();
    }

    async fn rows(&self, sql: &str, params: Vec<SqlValue>) -> Vec<SqlRow> {
        self.rt
            .sql()
            .reader()
            .await
            .unwrap()
            .query_all(SqlStatement::new(sql.to_owned(), params))
            .await
            .unwrap()
    }

    async fn row(&self, table: &str, id: &str) -> SqlRow {
        let mut rows = self
            .rows(
                &format!("SELECT * FROM {table} WHERE id = ?1"),
                vec![SqlValue::Text(id.into())],
            )
            .await;
        assert_eq!(rows.len(), 1, "{table}/{id}");
        rows.remove(0)
    }

    async fn entity(&self, namespace: &str, id: Uuid) -> Entity {
        self.rt
            .entities(&self.token(namespace))
            .unwrap()
            .get_entity_including_deleted(id)
            .await
            .unwrap()
            .unwrap()
    }

    /// Every row a restore may change, and the events it would append.
    async fn state(&self) -> Value {
        let mut state = serde_json::Map::new();
        for (name, sql) in [
            ("entities", "SELECT * FROM entities ORDER BY id"),
            ("tool_policy", "SELECT * FROM tool_policy ORDER BY id"),
            ("tool_grants", "SELECT * FROM tool_grants ORDER BY id"),
            (
                "events",
                "SELECT * FROM events WHERE kind = 'tool_registration_restored' ORDER BY id",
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
        let page = self
            .rt
            .events(&self.token("local"))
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

    async fn check(&self, actor: &str, tool: &str) -> Value {
        self.call("tool.check", json!({"actor":actor, "tool":tool}))
            .await
    }

    /// Whether the grant named by id is active through the by-id check, at the
    /// registry row's current pin.
    async fn grant_active(
        &self,
        ns: &str,
        grant: &str,
        actor: &str,
        tool: &str,
        row: Uuid,
    ) -> bool {
        let pin = RegistryPin::from_entity(&self.entity("owner", row).await).unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros();
        let mut reader = self.rt.sql().reader().await.unwrap();
        grant_is_active_on(
            reader.as_mut(),
            ns,
            grant,
            actor,
            tool,
            i64::try_from(now).unwrap(),
            Some(&pin),
            None,
        )
        .await
        .unwrap()
    }

    async fn restored_at(&self, row: Uuid) -> Value {
        let stamp = self.entity("owner", row).await.properties.unwrap()["restored_at"].clone();
        assert!(stamp.is_i64(), "{stamp}");
        stamp
    }

    async fn listed(&self, id: Uuid) -> bool {
        self.call("tool.list", json!({}))
            .await
            .to_string()
            .contains(&id.to_string())
    }
}

fn invalid_input(error: RuntimeError) -> String {
    let RuntimeError::InvalidInput(reason) = error else {
        panic!("expected InvalidInput, got {error:?}");
    };
    reason
}

/// The stored properties without the restore stamp.
fn properties_without_restore(entity: &Entity) -> Value {
    let mut properties = serde_json::to_value(entity).unwrap()["properties"].clone();
    if let Some(object) = properties.as_object_mut() {
        object.remove("restored_at");
    }
    properties
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn restore_returns_the_retired_row_without_its_authorization() {
    let f = Fixture::new(None);
    let id = f.register("local", "revived-skill").await;
    let pinned = f.grant("local", "revived-skill", "agent:holder").await;
    let exact = f
        .policy("local", "agent:user", "revived-skill", "allow")
        .await;
    assert_eq!(
        f.check("agent:holder", "revived-skill").await["source"],
        "grant"
    );
    assert_eq!(
        f.check("agent:user", "revived-skill").await["source"],
        "policy"
    );
    f.grant("local", VERB, RESTORER).await;
    let registered = f.entity("local", id).await;

    f.unregister("local", id).await;
    let retired = f.entity("local", id).await;
    let retired_at = retired.deleted_at.expect("the row is retired");
    assert!(f
        .registry
        .dispatch("tool.describe", json!({"tool":"revived-skill"}))
        .await
        .is_err());
    assert!(!f.listed(id).await);
    assert_ne!(
        f.check("agent:user", "revived-skill").await["source"],
        "policy"
    );

    let result = f
        .restore("local", json!({"tool":"revived-skill"}))
        .await
        .unwrap();
    assert_eq!(
        result,
        json!({
            "id": id, "full_id": id, "restored": true,
            "policies_not_reinstated": [
                {"id": exact, "actor": "agent:user", "decision": "allow", "scope": null},
            ],
            "grants_not_reinstated": [{"id": pinned, "actor": "agent:holder"}],
            "grants_invalidated": [],
            "policies_in_force": [],
            "post_commit_degradations": [],
        })
    );

    let restored = f.entity("local", id).await;
    assert!(restored.deleted_at.is_none());
    let (before, after) = (
        serde_json::to_value(&registered).unwrap(),
        serde_json::to_value(&restored).unwrap(),
    );
    for field in ["id", "namespace", "name", "kind", "tags", "created_at"] {
        assert_eq!(after[field], before[field], "{field}");
    }
    assert_eq!(
        properties_without_restore(&restored),
        properties_without_restore(&registered)
    );
    let restored_at = after["properties"]["restored_at"].as_i64().unwrap();
    assert!(restored_at > retired_at, "{restored_at} <= {retired_at}");
    assert_eq!(restored.updated_at, restored_at);

    let described = f
        .call("tool.describe", json!({"tool":"revived-skill"}))
        .await;
    assert_eq!(described["tool"]["full_id"], id.to_string());
    assert!(f.listed(id).await);
    let policy = f.row("tool_policy", &exact).await;
    assert!(!matches!(
        policy.get("deleted_at"),
        Some(SqlValue::Null) | None
    ));
    assert_eq!(
        f.row("tool_grants", &pinned).await.text("status").unwrap(),
        "revoked"
    );
    assert_eq!(
        f.check("agent:holder", "revived-skill").await["source"],
        "default"
    );
    assert_eq!(
        f.check("agent:user", "revived-skill").await["source"],
        "default"
    );

    let events = f.events(id, EventKind::ToolRegistrationRestored).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].verb, VERB);
    assert!(events[0].actor.contains("restorer"), "{}", events[0].actor);
    assert_eq!(
        events[0].payload,
        json!({
            "actor": events[0].actor, "id": id.to_string(),
            "retired_at": retired_at, "restored_at": restored_at,
        })
    );

    // The row is live now: a second call changes nothing.
    let state = f.state().await;
    let again = f.restore("local", json!({"tool":id})).await.unwrap();
    assert_eq!(again["restored"], false);
    assert_eq!(f.state().await, state);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn restore_ends_foreign_pins_decided_before_it() {
    let f = Fixture::new(None);
    let owner = f.token("owner");
    let viewer =
        f.rt.authorize_with_visibility(
            Namespace::parse("viewer").unwrap(),
            vec![Namespace::parse("owner").unwrap()],
        )
        .unwrap();
    let target = f.register("owner", "shared-skill").await;
    let earlier = json!({"tool":"shared-skill", "actor":"agent:earlier"});
    let request = f.call_for(&viewer, "tool.request", earlier.clone()).await["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let grant = f
        .call_for(&viewer, "tool.grant", json!({"id":request}))
        .await;
    assert_eq!(grant["grant"]["registry_id"], target.to_string());
    assert_eq!(
        f.call_for(&viewer, "tool.check", earlier.clone()).await["grant_id"],
        request
    );
    assert!(
        f.grant_active("viewer", &request, "agent:earlier", "shared-skill", target)
            .await
    );
    f.grant("owner", VERB, RESTORER).await;
    f.call_for(&owner, "tool.unregister", json!({"tool":target}))
        .await;

    let result = f
        .restore("owner", json!({"tool":target, "namespace":"owner"}))
        .await
        .unwrap();
    assert_eq!(result["restored"], true);
    // The foreign grant is not written: it stays granted and stops answering.
    assert_eq!(
        f.row("tool_grants", &request).await.text("status").unwrap(),
        "granted"
    );
    let after = f.call_for(&viewer, "tool.check", earlier).await;
    assert_eq!(after["registered"], true, "{after}");
    assert_ne!(after["grant_id"], request, "{after}");
    assert_ne!(after["source"], "grant", "{after}");
    // The by-id check answers the same for the same row.
    assert!(
        !f.grant_active("viewer", &request, "agent:earlier", "shared-skill", target)
            .await
    );

    std::thread::sleep(Duration::from_millis(2));
    let later = json!({"tool":"shared-skill", "actor":"agent:later"});
    let later_request = f.call_for(&viewer, "tool.request", later.clone()).await["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.call_for(&viewer, "tool.grant", json!({"id":later_request}))
        .await;
    let answered = f.call_for(&viewer, "tool.check", later).await;
    assert_eq!(answered["grant_id"], later_request, "{answered}");
    assert_eq!(answered["source"], "grant");
    assert!(
        f.grant_active(
            "viewer",
            &later_request,
            "agent:later",
            "shared-skill",
            target
        )
        .await
    );
}

/// The decision a check reports, without the fields a later call may change.
fn answer(check: &Value) -> Value {
    json!([
        check["decision"],
        check["source"],
        check["grant_id"],
        check["policy_id"]
    ])
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn restore_cut_off_survives_register_and_source_corrections() {
    let f = Fixture::new(None);
    let owner = f.token("owner");
    let viewer =
        f.rt.authorize_with_visibility(
            Namespace::parse("viewer").unwrap(),
            vec![Namespace::parse("owner").unwrap()],
        )
        .unwrap();
    let target = f.register("owner", "shared-skill").await;
    let earlier = json!({"tool":"shared-skill", "actor":"agent:earlier"});
    let request = f.call_for(&viewer, "tool.request", earlier.clone()).await["request_id"]
        .as_str()
        .unwrap()
        .to_owned();
    f.call_for(&viewer, "tool.grant", json!({"id":request}))
        .await;
    f.grant("owner", VERB, RESTORER).await;
    f.grant("owner", "tool.correct_source", RESTORER).await;
    f.call_for(&owner, "tool.unregister", json!({"tool":target}))
        .await;
    f.restore("owner", json!({"tool":target, "namespace":"owner"}))
        .await
        .unwrap();
    let stamp = f.restored_at(target).await;
    let after_restore = answer(&f.call_for(&viewer, "tool.check", earlier.clone()).await);
    assert_ne!(after_restore[1], "grant", "{after_restore}");

    let registered = f
        .call(
            "tool.register",
            json!({"namespace":"owner", "name":"shared-skill", "kind":"skill",
                "source":"skills:dir", "side_effect":"write",
                "description":"restore witness, described again"}),
        )
        .await;
    assert_eq!(
        registered["tool"]["full_id"],
        target.to_string(),
        "{registered}"
    );
    assert_eq!(f.restored_at(target).await, stamp);

    let correct = |source: &str| {
        f.registry.dispatch_with_identity(
            "tool.correct_source",
            json!({"tool":target, "source":source, "namespace":"owner"}),
            Some(identity("owner", RESTORER)),
        )
    };
    let away = correct("skills:moved").await.unwrap();
    assert_eq!(away["updated"], true, "{away}");
    assert_eq!(f.restored_at(target).await, stamp);
    let back = correct("skills:dir").await.unwrap();
    assert_eq!(back["updated"], true, "{back}");
    assert_eq!(f.restored_at(target).await, stamp);

    assert_eq!(
        answer(&f.call_for(&viewer, "tool.check", earlier.clone()).await),
        after_restore
    );
    assert!(
        !f.grant_active("viewer", &request, "agent:earlier", "shared-skill", target)
            .await
    );

    // Control: the definition is back at the pinned digest, so the stamp is the
    // only thing refusing the earlier grant. Without it the grant answers.
    f.write(
        "UPDATE entities SET properties = json_remove(properties, '$.restored_at'), \
         version = version + 1 WHERE id = ?1",
        vec![SqlValue::Text(target.to_string())],
    )
    .await;
    let unstamped = f.call_for(&viewer, "tool.check", earlier).await;
    assert_eq!(unstamped["source"], "grant", "{unstamped}");
    assert_eq!(unstamped["grant_id"], request, "{unstamped}");

    // A registration that rewrites a policy input keeps the stamp as well.
    let other = f.register("owner", "tightened-skill").await;
    f.unregister("owner", other).await;
    f.restore("owner", json!({"tool":other, "namespace":"owner"}))
        .await
        .unwrap();
    let other_stamp = f.restored_at(other).await;
    f.call(
        "tool.register",
        json!({"namespace":"owner", "name":"tightened-skill", "kind":"skill",
            "source":"skills:dir", "side_effect":"irreversible", "description":"restore witness"}),
    )
    .await;
    let properties = f.entity("owner", other).await.properties.unwrap();
    assert_eq!(properties["side_effect"], "irreversible", "{properties}");
    assert_eq!(properties["restored_at"], other_stamp, "{properties}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn restore_ends_unpinned_grants_and_reports_policies_in_force() {
    let f = Fixture::new(None);
    let id = f.register("local", "gap-skill").await;
    f.grant("local", VERB, RESTORER).await;
    f.unregister("local", id).await;

    let interim = f.grant("local", "gap-skill", "agent:interim").await;
    let check = f.check("agent:interim", "gap-skill").await;
    assert_eq!(check["source"], "grant", "{check}");
    assert_eq!(check["grant_id"], interim);
    let later = f.policy("local", "agent:later", "gap-skill", "allow").await;
    let elsewhere = f.grant("other", "gap-skill", "agent:interim").await;

    let result = f.restore("local", json!({"tool":id})).await.unwrap();
    assert_eq!(
        result["grants_invalidated"],
        json!([{"id": interim, "actor": "agent:interim"}])
    );
    assert_eq!(
        result["policies_in_force"],
        json!([{"id": later, "actor": "agent:later", "decision": "allow", "scope": null}])
    );
    let ended = f.row("tool_grants", &interim).await;
    assert_eq!(
        ended.text("invalidated_by_registry_id").unwrap(),
        id.to_string()
    );
    let after = f.check("agent:interim", "gap-skill").await;
    assert_ne!(after["source"], "grant", "{after}");
    let decided = f.check("agent:later", "gap-skill").await;
    assert_eq!(decided["source"], "policy", "{decided}");
    assert_eq!(decided["decision"], "allow");
    // Another namespace's grant on the same label is not written.
    assert!(matches!(
        f.row("tool_grants", &elsewhere)
            .await
            .get("invalidated_by_registry_id"),
        Some(SqlValue::Null) | None
    ));
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn restore_refusals_change_nothing() {
    let f = Fixture::new(None);
    let id = f.register("local", "refused-skill").await;
    f.unregister("local", id).await;

    // No grant on the verb: the default decision is returned.
    let state = f.state().await;
    let RuntimeError::Khive(error) = f.restore("local", json!({"tool":id})).await.unwrap_err()
    else {
        panic!("expected an authorization refusal");
    };
    assert_eq!(
        error.kind(),
        khive_types::ErrorKind::Unauthorized,
        "{error}"
    );
    assert_eq!(f.state().await, state);

    // An allow the caller could write for itself does not admit.
    f.policy("local", RESTORER, VERB, "allow").await;
    let state = f.state().await;
    assert!(matches!(
        f.restore("local", json!({"tool":id})).await.unwrap_err(),
        RuntimeError::Khive(_)
    ));
    assert_eq!(f.state().await, state);
    f.call("tool.policy_delete", json!({"actor":RESTORER, "tool":VERB}))
        .await;

    f.grant("local", VERB, RESTORER).await;
    let foreign = f.register("other", "foreign-skill").await;
    f.unregister("other", foreign).await;
    let twin = f.register("local", "Twin-Skill").await;
    f.unregister("local", twin).await;
    let holder = f.register("local", "holder-skill").await;
    // Store maintenance outside the public verbs can leave a live row on the name.
    f.write(
        "UPDATE entities SET name = 'twin-skill', version = version + 1 WHERE id = ?1",
        vec![SqlValue::Text(holder.to_string())],
    )
    .await;

    for (args, named) in [
        (json!({"tool":id, "source":"skills:x"}), "refused argument"),
        (json!({"tool":twin}), "holds the name"),
    ] {
        let state = f.state().await;
        let reason = invalid_input(f.restore("local", args.clone()).await.unwrap_err());
        assert!(reason.contains(named), "{args}: {reason}");
        assert_eq!(f.state().await, state, "{args}");
    }
    for args in [
        json!({"tool":"no-such-skill"}),
        json!({"tool":Uuid::new_v4()}),
        json!({"tool":foreign}),
    ] {
        let state = f.state().await;
        assert!(f.restore("local", args.clone()).await.is_err(), "{args}");
        assert_eq!(f.state().await, state, "{args}");
    }
    assert!(f.entity("local", twin).await.deleted_at.is_some());
    assert!(f.entity("other", foreign).await.deleted_at.is_some());

    let live = f.register("local", "live-skill").await;
    let state = f.state().await;
    let result = f.restore("local", json!({"tool":live})).await.unwrap();
    assert_eq!(result["restored"], false);
    assert_eq!(f.state().await, state);

    // The same call is admitted once the refused condition is gone.
    assert_eq!(
        f.restore("local", json!({"tool":id})).await.unwrap()["restored"],
        true
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn other_verbs_keep_refusing_the_retired_row() {
    let f = Fixture::new(None);
    let id = f.register("local", "kept-retired").await;
    f.unregister("local", id).await;
    for (verb, args) in [
        ("tool.register", json!({"name":"kept-retired"})),
        (
            "tool.ingest",
            json!({"source":"mcp","server":"fixture","tools":[{"name":"kept-retired"}]}),
        ),
    ] {
        let error = f.registry.dispatch(verb, args).await.unwrap_err();
        assert!(error.to_string().contains("retired"), "{verb}: {error}");
    }
    let error = f
        .registry
        .dispatch("restore", json!({"id":id}))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("registry row"), "{error}");
    assert!(f.entity("local", id).await.deleted_at.is_some());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn restore_reports_an_index_failure_after_commit() {
    let f = Fixture::new(None);
    let id = f.register("local", "indexed-skill").await;
    f.grant("local", VERB, RESTORER).await;
    f.unregister("local", id).await;
    f.write(
        format!(
            "CREATE TRIGGER fail_restore_index BEFORE INSERT ON fts_entities_rowids \
             WHEN NEW.subject_id = '{id}' BEGIN SELECT RAISE(ABORT, 'restore index fault'); END"
        ),
        vec![],
    )
    .await;
    let result = f.restore("local", json!({"tool":id})).await.unwrap();
    assert_eq!(result["restored"], true);
    let degradations = result["post_commit_degradations"].as_array().unwrap();
    assert!(!degradations.is_empty(), "{result}");
    assert!(f.entity("local", id).await.deleted_at.is_none());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn both_verbs_agree_in_catalog_dispatch_and_classification() {
    let gate = Arc::new(ReadOnlyGate::default());
    let f = Fixture::new(Some(gate.clone()));
    let catalog = f.call("verbs", json!({"pack":"tool"})).await;
    for (verb, expected) in [
        ("tool.correct_source", vec!["tool", "source", "namespace"]),
        (VERB, vec!["tool", "namespace"]),
    ] {
        assert_eq!(classify_operation(verb), Some(OperationAccess::Write));
        let entries = catalog["verbs"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["verb"] == verb)
            .count();
        assert_eq!(entries, 1, "{verb}: {catalog}");
        let handler = f
            .registry
            .all_verbs()
            .into_iter()
            .find(|handler| handler.name == verb)
            .unwrap();
        let params: Vec<&str> = handler.params.iter().map(|param| param.name).collect();
        assert_eq!(params, expected, "{verb}");
    }

    let live = f.register("local", "gated-live").await;
    let retired = f.register("local", "gated-retired").await;
    f.unregister("local", retired).await;
    f.grant("local", VERB, RESTORER).await;
    f.grant("local", "tool.correct_source", RESTORER).await;
    gate.read_only.store(true, Ordering::SeqCst);
    let state = f.state().await;
    for (verb, args) in [
        (
            "tool.correct_source",
            json!({"tool":live, "source":"skills:moved"}),
        ),
        (VERB, json!({"tool":retired})),
    ] {
        let error = f
            .registry
            .dispatch_with_identity(verb, args, Some(identity("local", RESTORER)))
            .await
            .unwrap_err();
        assert!(
            matches!(error, RuntimeError::PermissionDenied { .. }),
            "{verb}: {error:?}"
        );
        assert_eq!(f.state().await, state, "{verb}");
    }
    gate.read_only.store(false, Ordering::SeqCst);
    assert_eq!(
        f.restore("local", json!({"tool":retired})).await.unwrap()["restored"],
        true
    );
}

#[path = "restore/clock.rs"]
mod clock;
