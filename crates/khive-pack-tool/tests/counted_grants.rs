//! Counted grants (ADR-180 Amendment 9 item 7) through the verb registry and
//! the spend unit.

use khive_pack_kg::KgPack;
use khive_pack_tool::policy::{spend_grant_use, GrantSpend};
use khive_pack_tool::{RegistryPin, ToolPack};
use khive_runtime::{
    KhiveRuntime, Namespace, RequestIdentity, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{Entity, SqlStatement, SqlValue};
use serde_json::{json, Value};

const ACTOR: &str = "agent:requester";
const TOOL: &str = "send_mail";

struct Fixture {
    rt: KhiveRuntime,
    registry: VerbRegistry,
}

impl Fixture {
    fn new() -> Self {
        Self::on(KhiveRuntime::memory().expect("memory runtime"))
    }

    /// The pack loaded over an existing store, as a daemon boot loads it.
    fn on(rt: KhiveRuntime) -> Self {
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("agent:approver".into()));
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

    async fn call_err(&self, verb: &str, args: Value) -> String {
        match self.registry.dispatch(verb, args).await {
            Ok(value) => panic!("{verb} unexpectedly succeeded: {value}"),
            Err(error) => error.to_string(),
        }
    }

    async fn register(&self, name: &str) -> Entity {
        let tool = self
            .call(
                "tool.register",
                json!({"name":name, "source":"mcp:fixture", "side_effect":"write"}),
            )
            .await["tool"]
            .clone();
        let token = self.rt.authorize(Namespace::local()).unwrap();
        self.rt
            .get_entity(&token, tool["full_id"].as_str().unwrap().parse().unwrap())
            .await
            .unwrap()
    }

    async fn request(&self, name: &str, actor: &str) -> String {
        self.call("tool.request", json!({"tool":name, "actor":actor}))
            .await["request_id"]
            .as_str()
            .expect("request row")
            .to_string()
    }

    async fn check(&self, name: &str, actor: &str) -> Value {
        self.call("tool.check", json!({"tool":name, "actor":actor}))
            .await
    }

    async fn row(&self, id: &str) -> Value {
        self.call("tool.requests", json!({})).await["requests"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .expect("grant row")
            .clone()
    }

    async fn write(&self, sql: &str, params: Vec<SqlValue>) {
        self.rt
            .sql()
            .writer()
            .await
            .unwrap()
            .execute(SqlStatement {
                sql: sql.into(),
                params,
                label: None,
            })
            .await
            .unwrap();
    }

    async fn spend(&self, id: &str, actor: &str, pin: &RegistryPin) -> GrantSpend {
        spend_grant_use(&self.rt, "local", id, actor, TOOL, Some(pin), None)
            .await
            .expect("spend unit")
    }
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_counted_grant_reports_uses_left_and_a_check_spends_nothing() {
    let f = Fixture::new();
    f.register(TOOL).await;
    let id = f.request(TOOL, ACTOR).await;
    let granted = f.call("tool.grant", json!({"id":id, "uses":2})).await;
    assert_eq!(granted["grant"]["status"], "granted");
    assert_eq!(granted["grant"]["uses_left"], 2);
    for _ in 0..3 {
        let checked = f.check(TOOL, ACTOR).await;
        assert_eq!(checked["decision"], "allow", "{checked}");
        assert_eq!(checked["source"], "grant");
        assert_eq!(checked["grant_id"], id);
        assert_eq!(checked["uses_left"], 2, "{checked}");
    }
    assert_eq!(f.row(&id).await["uses_left"], 2);

    // An uncounted grant keeps the decision object it had: no uses_left key.
    let other = f.request("other_tool", ACTOR).await;
    f.call("tool.grant", json!({"id":other})).await;
    let checked = f.check("other_tool", ACTOR).await;
    assert_eq!(checked["grant_id"], other);
    assert!(checked.get("uses_left").is_none(), "{checked}");
    assert!(f.row(&other).await["uses_left"].is_null());
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn uses_must_be_a_positive_integer() {
    let f = Fixture::new();
    f.register(TOOL).await;
    let id = f.request(TOOL, ACTOR).await;
    for uses in [json!(0), json!(-1), json!(1.5), json!("2")] {
        let error = f
            .call_err("tool.grant", json!({"id":id, "uses":uses}))
            .await;
        assert!(
            error.contains("uses must be a positive integer")
                || error.contains("uses must be an integer"),
            "{uses}: {error}"
        );
        assert_eq!(f.row(&id).await["status"], "requested");
    }
    let checked = f.check(TOOL, ACTOR).await;
    assert_eq!(checked["source"], "default", "{checked}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn one_use_is_spent_once_and_the_spent_grant_stays_granted_but_not_live() {
    let f = Fixture::new();
    let entity = f.register(TOOL).await;
    let pin = RegistryPin::from_entity(&entity).unwrap();
    let id = f.request(TOOL, ACTOR).await;
    f.call("tool.grant", json!({"id":id, "uses":1})).await;

    // Of two units racing for the one use, exactly one consumes it.
    let (first, second) = tokio::join!(f.spend(&id, ACTOR, &pin), f.spend(&id, ACTOR, &pin));
    let mut outcomes = vec![first, second];
    outcomes.sort_by_key(|outcome| format!("{outcome:?}"));
    assert_eq!(
        outcomes,
        vec![GrantSpend::Consumed { uses_left: 0 }, GrantSpend::NotLive]
    );

    let row = f.row(&id).await;
    assert_eq!(row["status"], "granted");
    assert_eq!(row["uses_left"], 0);
    let checked = f.check(TOOL, ACTOR).await;
    assert_eq!(checked["decision"], "ask", "{checked}");
    assert_eq!(checked["source"], "default");
    assert_eq!(f.spend(&id, ACTOR, &pin).await, GrantSpend::NotLive);
    assert_eq!(f.row(&id).await["uses_left"], 0);

    // A further call needs a new request.
    let again = f.request(TOOL, ACTOR).await;
    assert_ne!(again, id);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_spend_checks_the_named_grant_for_the_caller_and_the_pin() {
    let f = Fixture::new();
    let entity = f.register(TOOL).await;
    let pin = RegistryPin::from_entity(&entity).unwrap();
    let id = f.request(TOOL, ACTOR).await;
    f.call("tool.grant", json!({"id":id, "uses":1})).await;

    assert_eq!(
        f.spend(&id, "agent:someone-else", &pin).await,
        GrantSpend::NotLive
    );
    let other = f.register("another_tool").await;
    let other_pin = RegistryPin::from_entity(&other).unwrap();
    assert_eq!(f.spend(&id, ACTOR, &other_pin).await, GrantSpend::NotLive);
    assert_eq!(
        spend_grant_use(&f.rt, "local", &id, ACTOR, TOOL, None, None)
            .await
            .unwrap(),
        GrantSpend::NotLive,
        "a None pin reads a pinned grant as not live"
    );
    assert_eq!(f.row(&id).await["uses_left"], 1, "nothing was spent");
    assert_eq!(
        f.spend(&id, ACTOR, &pin).await,
        GrantSpend::Consumed { uses_left: 0 }
    );
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_spend_that_fails_after_its_decrement_rolls_the_decrement_back() {
    let f = Fixture::new();
    let entity = f.register(TOOL).await;
    let pin = RegistryPin::from_entity(&entity).unwrap();
    let id = f.request(TOOL, ACTOR).await;
    f.call("tool.grant", json!({"id":id, "uses":3})).await;
    // Once the count changes, the row moves to another id, so the unit's
    // read-back of the grant finds nothing and the unit fails after its write.
    f.rt.backend()
        .apply_pack_ddl_statements(&[
            "CREATE TRIGGER move_spent_grant AFTER UPDATE OF uses_left ON tool_grants \
             BEGIN UPDATE tool_grants SET id = NEW.id || '-moved' WHERE id = NEW.id; END",
        ])
        .unwrap();

    let error = spend_grant_use(&f.rt, "local", &id, ACTOR, TOOL, Some(&pin), None)
        .await
        .expect_err("the read-back finds no grant");
    assert!(error.to_string().contains("lost its count"), "{error}");

    // The decrement and the move were rolled back together.
    let moved = format!("{id}-moved");
    let rows = f.call("tool.requests", json!({})).await["requests"].clone();
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .all(|row| row["id"] != moved),
        "{rows}"
    );
    assert_eq!(f.row(&id).await["uses_left"], 3);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_grant_decision_that_fails_after_its_update_rolls_the_decision_back() {
    let f = Fixture::new();
    f.register(TOOL).await;
    let id = f.request(TOOL, ACTOR).await;
    // Once the status changes, the row moves to another id, so the unit's
    // read-back of the decided grant finds nothing after its write.
    f.rt.backend()
        .apply_pack_ddl_statements(&[
            "CREATE TRIGGER move_decided_grant AFTER UPDATE OF status ON tool_grants \
             BEGIN UPDATE tool_grants SET id = NEW.id || '-moved' WHERE id = NEW.id; END",
        ])
        .unwrap();

    let error = f.call_err("tool.grant", json!({"id":id, "uses":2})).await;
    assert!(error.contains("disappeared"), "{error}");

    // The decision and the move were rolled back together.
    let moved = format!("{id}-moved");
    let rows = f.call("tool.requests", json!({})).await["requests"].clone();
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .all(|row| row["id"] != moved),
        "{rows}"
    );
    let row = f.row(&id).await;
    assert_eq!(row["status"], "requested", "{row}");
    assert!(row["uses_left"].is_null(), "{row}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn an_uncounted_grant_spends_nothing() {
    let f = Fixture::new();
    let entity = f.register(TOOL).await;
    let pin = RegistryPin::from_entity(&entity).unwrap();
    let id = f.request(TOOL, ACTOR).await;
    f.call("tool.grant", json!({"id":id})).await;
    for _ in 0..2 {
        assert_eq!(f.spend(&id, ACTOR, &pin).await, GrantSpend::Uncounted);
    }
    assert!(f.row(&id).await["uses_left"].is_null());
    assert_eq!(f.check(TOOL, ACTOR).await["source"], "grant");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn revoking_a_counted_grant_keeps_its_count_and_ends_it() {
    let f = Fixture::new();
    let entity = f.register(TOOL).await;
    let pin = RegistryPin::from_entity(&entity).unwrap();
    let id = f.request(TOOL, ACTOR).await;
    f.call("tool.grant", json!({"id":id, "uses":3})).await;
    f.call("tool.revoke", json!({"id":id})).await;
    let row = f.row(&id).await;
    assert_eq!(row["status"], "revoked");
    assert_eq!(row["uses_left"], 3);
    assert_eq!(f.spend(&id, ACTOR, &pin).await, GrantSpend::NotLive);
    assert_eq!(f.check(TOOL, ACTOR).await["source"], "default");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_grant_decision_sets_the_count_and_a_decided_grant_is_not_granted_again() {
    let f = Fixture::new();

    // A revoked counted grant keeps its count and is not granted again.
    let revoked = f.request("tool_revoked", ACTOR).await;
    f.call("tool.grant", json!({"id":revoked, "uses":3})).await;
    f.call("tool.revoke", json!({"id":revoked})).await;
    let error = f.call_err("tool.grant", json!({"id":revoked})).await;
    assert!(error.contains("cannot move it to granted"), "{error}");
    let row = f.row(&revoked).await;
    assert_eq!(
        (row["status"].as_str(), row["uses_left"].as_i64()),
        (Some("revoked"), Some(3))
    );

    // A granted counted grant is not granted again, with or without a count.
    let granted = f.request("tool_granted", ACTOR).await;
    f.call("tool.grant", json!({"id":granted, "uses":2})).await;
    for args in [json!({"id":granted}), json!({"id":granted, "uses":5})] {
        let error = f.call_err("tool.grant", args).await;
        assert!(error.contains("cannot move it to granted"), "{error}");
    }
    assert_eq!(f.row(&granted).await["uses_left"], 2);

    // A denied grant keeps its count; granting it again is a new decision,
    // which sets the count it names, and none leaves it uncounted.
    let denied = f.request("tool_denied", ACTOR).await;
    f.call("tool.grant", json!({"id":denied, "uses":3})).await;
    f.call("tool.deny", json!({"id":denied})).await;
    assert_eq!(f.row(&denied).await["uses_left"], 3);
    f.call("tool.grant", json!({"id":denied, "uses":1})).await;
    assert_eq!(f.row(&denied).await["uses_left"], 1);
    f.call("tool.deny", json!({"id":denied})).await;
    f.call("tool.grant", json!({"id":denied})).await;
    assert!(f.row(&denied).await["uses_left"].is_null());
    let checked = f.check("tool_denied", ACTOR).await;
    assert_eq!(checked["grant_id"], denied, "{checked}");
    assert!(checked.get("uses_left").is_none(), "{checked}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_stored_count_that_is_not_a_count_does_not_allow() {
    let f = Fixture::new();
    f.register(TOOL).await;
    let id = f.request(TOOL, ACTOR).await;
    f.call("tool.grant", json!({"id":id})).await;
    // A negative count is not live: the decision falls through.
    f.write(
        "UPDATE tool_grants SET uses_left = -1 WHERE id = ?1",
        vec![SqlValue::Text(id.clone())],
    )
    .await;
    assert_eq!(f.check(TOOL, ACTOR).await["source"], "default");
    // Text passes the SQL comparison, so the selected row must fail to decode
    // instead of allowing.
    f.write(
        "UPDATE tool_grants SET uses_left = 'many' WHERE id = ?1",
        vec![SqlValue::Text(id.clone())],
    )
    .await;
    let error = f
        .call_err("tool.check", json!({"tool":TOOL, "actor":ACTOR}))
        .await;
    assert!(error.contains("uses_left"), "{error}");
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_counted_grant_admits_one_correction_and_is_spent_by_it() {
    const CORRECTOR: &str = "agent:corrector";
    let f = Fixture::new();
    let tool = f
        .call(
            "tool.register",
            json!({"name":"fixture-skill", "kind":"skill", "source":"skills:old", "side_effect":"write"}),
        )
        .await;
    let id = f.request("tool.correct_source", CORRECTOR).await;
    f.call("tool.grant", json!({"id":id, "uses":1})).await;
    let correct = |source: &str| {
        f.registry.dispatch_with_identity(
            "tool.correct_source",
            json!({"tool":"fixture-skill", "source":source}),
            Some(RequestIdentity {
                namespace: "local".into(),
                actor_id: Some(CORRECTOR.into()),
                ..Default::default()
            }),
        )
    };
    let source = || async {
        f.call("tool.describe", json!({"tool":tool["tool"]["full_id"]}))
            .await["tool"]["source"]
            .clone()
    };

    // Refused before the write unit: no use is spent.
    let scheme = correct("mcp:other")
        .await
        .expect_err("a different scheme is refused");
    assert!(scheme.to_string().contains("scheme"), "{scheme}");
    assert_eq!(f.row(&id).await["uses_left"], 1);
    // A correction that changes nothing spends nothing.
    let unchanged = correct("skills:old").await.unwrap();
    assert_eq!(unchanged["unchanged"], true, "{unchanged}");
    assert_eq!(f.row(&id).await["uses_left"], 1);

    // The change and the use commit together.
    let corrected = correct("skills:new").await.unwrap();
    assert_eq!(corrected["updated"], true, "{corrected}");
    assert_eq!(source().await, "skills:new");
    let row = f.row(&id).await;
    assert_eq!(row["status"], "granted", "{row}");
    assert_eq!(row["uses_left"], 0, "{row}");
    // The spent grant no longer answers tool.check for the caller.
    let check = f.check("tool.correct_source", CORRECTOR).await;
    assert_ne!(check["source"], "grant", "{check}");
    assert!(check.get("uses_left").is_none(), "{check}");

    // The next correction is refused with the decision object and changes nothing.
    let further = correct("skills:newer")
        .await
        .expect_err("the grant's one use is spent");
    assert!(matches!(further, RuntimeError::Khive(_)), "{further:?}");
    let message = further.to_string();
    assert!(message.contains("requires an active grant"), "{message}");
    assert!(message.contains("\"decision\""), "{message}");
    assert_eq!(source().await, "skills:new");
    assert_eq!(f.row(&id).await["uses_left"], 0);
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_counted_grant_does_not_admit_restore() {
    const RESTORER: &str = "agent:restorer";
    let f = Fixture::new();
    let id = f.request("tool.restore", RESTORER).await;
    f.call("tool.grant", json!({"id":id, "uses":1})).await;
    let identity = RequestIdentity {
        namespace: "local".into(),
        actor_id: Some(RESTORER.into()),
        ..Default::default()
    };
    let error = f
        .registry
        .dispatch_with_identity(
            "tool.restore",
            json!({"tool":"fixture-skill"}),
            Some(identity),
        )
        .await
        .expect_err("a counted grant does not admit the restore");
    assert!(matches!(error, RuntimeError::Khive(_)), "{error:?}");
    assert!(error.to_string().contains("counted grant"), "{error}");
    assert_eq!(f.row(&id).await["uses_left"], 1);
}

/// `sql/002-grants.sql` as it stood before counted grants: the table a store
/// that has already run the tool pack holds.
const GRANTS_BEFORE_COUNTS: &str = "CREATE TABLE IF NOT EXISTS tool_grants (
    id TEXT PRIMARY KEY,
    namespace TEXT NOT NULL,
    actor TEXT NOT NULL,
    tool TEXT NOT NULL,
    scope TEXT,
    reason TEXT,
    status TEXT NOT NULL,
    requested_at INTEGER NOT NULL,
    decided_at INTEGER,
    decided_by TEXT,
    expires_at INTEGER,
    decision_note TEXT,
    registry_id TEXT,
    definition_digest TEXT,
    invalidated_by_registry_id TEXT,
    invalidated_at INTEGER
);";

async fn has_uses_left(rt: &KhiveRuntime) -> bool {
    let rows = rt
        .sql()
        .reader()
        .await
        .unwrap()
        .query_all(SqlStatement {
            sql: "SELECT name FROM pragma_table_info('tool_grants') WHERE name = 'uses_left'"
                .into(),
            params: vec![],
            label: None,
        })
        .await
        .unwrap();
    rows.len() == 1
}

async fn columns_named(rt: &KhiveRuntime, names: &[&str]) -> usize {
    let mut found = 0;
    for name in names {
        let rows = rt
            .sql()
            .reader()
            .await
            .unwrap()
            .query_all(SqlStatement {
                sql: "SELECT name FROM pragma_table_info('tool_grants') WHERE name = ?1".into(),
                params: vec![SqlValue::Text((*name).into())],
                label: None,
            })
            .await
            .unwrap();
        found += rows.len();
    }
    found
}

#[tokio::test]
#[serial_test::serial(config_ledger)]
async fn a_store_whose_grants_table_predates_counts_gains_the_column_and_counts() {
    let rt = KhiveRuntime::memory().expect("memory runtime");
    rt.backend()
        .apply_pack_ddl_statements(&[GRANTS_BEFORE_COUNTS])
        .unwrap();
    rt.sql()
        .writer()
        .await
        .unwrap()
        .execute(SqlStatement {
            sql: "INSERT INTO tool_grants \
                  (id, namespace, actor, tool, status, requested_at, decided_at, decided_by) \
                  VALUES ('grant-before', 'local', ?1, 'legacy_tool', 'granted', 1, 1, 'agent:approver')"
                .into(),
            params: vec![SqlValue::Text(ACTOR.into())],
            label: None,
        })
        .await
        .unwrap();
    assert!(!has_uses_left(&rt).await);

    let f = Fixture::on(rt);
    assert!(
        has_uses_left(&f.rt).await,
        "the pack's schema adds the column"
    );
    assert!(f.row("grant-before").await["uses_left"].is_null());
    // The table also predates calls held by a request: it gains those
    // columns, and its rows hold no call.
    let held = [
        "args_digest",
        "call_args",
        "call_consumed_at",
        "call_receipt_id",
    ];
    assert_eq!(columns_named(&f.rt, &held).await, held.len());
    assert!(f.row("grant-before").await["args_digest"].is_null());
    let before = f.check("legacy_tool", ACTOR).await;
    assert_eq!(before["decision"], "allow", "{before}");
    assert_eq!(before["grant_id"], "grant-before");
    assert!(before.get("uses_left").is_none(), "{before}");

    let entity = f.register(TOOL).await;
    let pin = RegistryPin::from_entity(&entity).unwrap();
    let id = f.request(TOOL, ACTOR).await;
    let granted = f.call("tool.grant", json!({"id":id, "uses":1})).await;
    assert_eq!(granted["grant"]["uses_left"], 1, "{granted}");
    assert_eq!(f.check(TOOL, ACTOR).await["uses_left"], 1);
    assert_eq!(
        f.spend(&id, ACTOR, &pin).await,
        GrantSpend::Consumed { uses_left: 0 }
    );
    assert_eq!(f.check(TOOL, ACTOR).await["source"], "default");
}
