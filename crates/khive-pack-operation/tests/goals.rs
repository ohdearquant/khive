//! Operations opened with no type, the goal list and word list of a namespace, and the goals an
//! operation is opened for (ADR-222 A15.1 and A15.2), against an in-memory store holding the
//! joint filing of the acceptance cases.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{SqlStatement, SqlValue};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "filing-types";
const OFFICE: &str = "local";
const AS_OF: &str = "2100-01-01T00:00:00.000000Z";

fn author() -> RequestIdentity {
    RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("type-author".to_owned()),
        ..Default::default()
    }
}

/// An actor that writes operations in the office's namespace and reads the types.
fn clerk() -> RequestIdentity {
    RequestIdentity {
        namespace: OFFICE.to_owned(),
        actor_id: Some("clerk-x".to_owned()),
        visible_namespaces: vec![TYPES.to_owned()],
        ..Default::default()
    }
}

fn person(key: &str) -> Value {
    json!({"kind": "person", "key": key})
}

fn goal_list(version: i64, terms: &[&str]) -> Value {
    let goals: Vec<Value> = terms.iter().map(|term| json!({"term": term})).collect();
    json!({"goal_list": {"version": version, "goals": goals}})
}

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
}

impl Store {
    async fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("clerk-x".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("clerk-x".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self { registry, runtime };
        let document: Value =
            serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
        store
            .call(
                author(),
                "operation.define",
                json!({"document": document, "namespace": TYPES}),
            )
            .await
            .expect("the joint filing is published");
        store
    }

    async fn call(
        &self,
        identity: RequestIdentity,
        verb: &str,
        params: Value,
    ) -> Result<Value, String> {
        self.registry
            .dispatch_with_identity(verb, params, Some(identity))
            .await
            .map_err(|e| e.to_string())
    }

    async fn open(&self, params: Value) -> Result<Value, String> {
        self.call(clerk(), "operation.open", params).await
    }

    /// Publishes `document` in the identity's namespace, named on the call.
    async fn define(&self, identity: RequestIdentity, document: Value) -> Result<Value, String> {
        let namespace = identity.namespace.clone();
        self.call(
            identity,
            "operation.define",
            json!({"document": document, "namespace": namespace}),
        )
        .await
    }

    /// The `value` column of every row the query returns, given `operation` as `?1`.
    async fn values(&self, sql: &str, operation: &str) -> Vec<String> {
        let mut reader = self.runtime.sql().reader().await.expect("sql reader");
        reader
            .query_all(SqlStatement::new(
                sql,
                vec![SqlValue::Text(operation.to_owned())],
            ))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
            .iter()
            .map(|row| row.text("value").expect("value").to_owned())
            .collect()
    }

    /// Every record of the operation as `sequence|kind|caller key|observed|payload`.
    async fn records(&self, operation: &str) -> Vec<String> {
        self.values(
            "SELECT sequence || '|' || kind || '|' || caller_key || '|' || observed_at_us \
             || '|' || CAST(payload_bytes AS TEXT) AS value FROM operation_records \
             WHERE operation_id = ?1 ORDER BY sequence",
            operation,
        )
        .await
    }

    async fn operation_count(&self) -> String {
        self.values(
            "SELECT CAST(count(*) AS TEXT) AS value FROM operations WHERE ?1 = ?1",
            "",
        )
        .await
        .concat()
    }
}

fn id(opened: &Value) -> String {
    opened["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("operation id in {opened}"))
        .to_owned()
}

/// 2030-01-02T03:04:05Z in microseconds since the epoch.
const STATED_US: i64 = 1_893_553_445_000_000;

#[tokio::test]
async fn an_operation_opened_with_no_type_records_its_goals_from_its_namespace_list() {
    let store = Store::new().await;
    let published = store
        .define(clerk(), goal_list(1, &["zoning permit", "renewal"]))
        .await
        .expect("the office publishes its goal list");
    assert_eq!(
        published["goal_list_published"]["version"], 1,
        "{published}"
    );
    assert_eq!(published["word_list_published"], Value::Null, "{published}");

    let opened = store
        .open(json!({
            "goals": ["zoning permit", "renewal", "zoning permit"],
            "observed_at": "2030-01-02T03:04:05Z",
        }))
        .await
        .expect("an operation opens with no type");
    assert_eq!(opened["type"], Value::Null, "{opened}");
    assert_eq!(opened["slots"], json!([]), "{opened}");
    assert_eq!(opened["goals"], json!(["zoning permit", "renewal"]));
    assert_eq!(opened["goal_list"]["namespace"], OFFICE, "{opened}");
    assert_eq!(opened["goal_list"]["version"], 1, "{opened}");
    assert_eq!(opened["opened_at"], "2030-01-02T03:04:05.000000Z");

    let operation = id(&opened);
    assert_eq!(
        store.records(&operation).await,
        [
            format!(
                "1|goal|open-goal:0|{STATED_US}|{{\"goal\":\"zoning permit\",\"kind\":\"goal\"}}"
            ),
            format!("2|goal|open-goal:1|{STATED_US}|{{\"goal\":\"renewal\",\"kind\":\"goal\"}}"),
        ]
    );
    assert_eq!(
        store
            .values(
                "SELECT CAST(opened_at_us AS TEXT) || '|' || COALESCE(definition_id, 'none') \
                 AS value FROM operations WHERE operation_id = ?1",
                &operation,
            )
            .await,
        [format!("{STATED_US}|none")]
    );
}

#[tokio::test]
async fn goals_are_read_from_the_namespace_the_operation_is_written_in_only() {
    let store = Store::new().await;
    // A namespace with no goal list refuses every goal, typed operation or not, and writes
    // nothing.
    for params in [
        json!({"goals": ["zoning permit"]}),
        json!({"type": "joint-filing", "goals": ["zoning permit"]}),
    ] {
        let refused = store.open(params).await.expect_err("no goal list");
        assert!(
            refused.contains("unknown_goal")
                && refused.contains("\"zoning permit\"")
                && refused.contains(&format!("{OFFICE} publishes none")),
            "{refused}"
        );
    }
    assert_eq!(store.operation_count().await, "0");

    // A list the call reads in another namespace is not the operation's list.
    store
        .define(author(), goal_list(1, &["zoning permit"]))
        .await
        .expect("the type namespace publishes a goal list");
    let refused = store
        .open(json!({"goals": ["zoning permit"]}))
        .await
        .expect_err("the office still publishes none");
    assert!(
        refused.contains("unknown_goal") && refused.contains(&format!("{OFFICE} publishes none")),
        "{refused}"
    );

    // The newest version of the office's own list is read; a term in another case or spacing
    // is told the listed term.
    store
        .define(clerk(), goal_list(1, &["inspection"]))
        .await
        .expect("version 1");
    store
        .define(clerk(), goal_list(2, &["zoning permit"]))
        .await
        .expect("version 2");
    let refused = store
        .open(json!({"goals": ["inspection"]}))
        .await
        .expect_err("inspection is not in version 2");
    assert!(
        refused.contains("unknown_goal")
            && refused.contains(&format!("goal list of {OFFICE} (v2)")),
        "{refused}"
    );
    let refused = store
        .open(json!({"goals": ["Zoning  Permit"]}))
        .await
        .expect_err("another spelling");
    assert!(
        refused.contains("unknown_goal")
            && refused.contains("the listed term is \"zoning permit\""),
        "{refused}"
    );
    assert_eq!(store.operation_count().await, "0");
    let opened = store
        .open(json!({"goals": ["zoning permit"]}))
        .await
        .expect("the listed term");
    assert_eq!(opened["goal_list"]["version"], 2, "{opened}");
}

#[tokio::test]
async fn a_typed_operation_reads_past_its_goals() {
    let store = Store::new().await;
    store
        .define(clerk(), goal_list(1, &["zoning permit"]))
        .await
        .expect("goal list");
    let bindings = json!({
        "applicant": [person("a1"), person("a2")],
        "office": {"kind": "office", "key": "registry"},
        "preparer": person("preparer-1"),
    });
    let mut frontiers = Vec::new();
    for goals in [json!([]), json!(["zoning permit"])] {
        let opened = store
            .open(json!({
                "type": "joint-filing",
                "bindings": bindings,
                "goals": goals,
                "observed_at": "2030-01-02T03:04:05Z",
            }))
            .await
            .expect("a typed operation opens with its goals");
        let operation = id(&opened);
        let records = store.records(&operation).await;
        // The stated time applies to every binding as well.
        assert!(
            records
                .iter()
                .all(|record| record.contains(&format!("|{STATED_US}|"))),
            "{records:?}"
        );
        let mut frontier = store
            .call(
                clerk(),
                "operation.frontier",
                json!({"operation": operation, "as_of": AS_OF}),
            )
            .await
            .expect("the frontier reads past a goal");
        let applied = frontier["records_applied"].take();
        frontier["operation_id"].take();
        frontiers.push((applied, frontier, records.len()));
        store
            .call(
                clerk(),
                "operation.check",
                json!({"operation": operation, "as_of": AS_OF}),
            )
            .await
            .expect("the check reads past a goal");
    }
    let (without, with) = (&frontiers[0], &frontiers[1]);
    assert_eq!(with.2, without.2 + 1);
    assert_eq!(with.0, json!(without.0.as_u64().expect("a count") + 1));
    assert_eq!(with.1, without.1);
}

#[tokio::test]
async fn what_an_untyped_open_does_not_take_is_refused_by_name() {
    let store = Store::new().await;
    for (params, expected) in [
        (json!({"version": 1}), "given only with type"),
        (json!({"type_namespace": TYPES}), "given only with type"),
        (
            json!({"bindings": {"applicant": person("a1")}}),
            "kind_not_available",
        ),
        (json!({"goals": "zoning permit"}), "goals must be an array"),
        (
            json!({"goals": [" "]}),
            "goals[0] must be a non-empty string",
        ),
    ] {
        let refused = store.open(params.clone()).await.expect_err("refused");
        assert!(refused.contains(expected), "{params}: {refused}");
    }
    assert_eq!(store.operation_count().await, "0");

    // Verbs that read a type refuse an operation with none, naming why.
    let operation = id(&store.open(json!({})).await.expect("no type, no goals"));
    for (verb, params) in [
        (
            "operation.frontier",
            json!({"operation": operation, "as_of": AS_OF}),
        ),
        (
            "operation.check",
            json!({"operation": operation, "as_of": AS_OF}),
        ),
        (
            "operation.record",
            json!({"operation": operation, "items": [{"kind": "act", "key": "k", "step": "request"}]}),
        ),
    ] {
        let refused = store
            .call(clerk(), verb, params)
            .await
            .expect_err("an untyped operation");
        assert!(
            refused.contains(&format!("operation {operation} was opened with no type")),
            "{verb}: {refused}"
        );
    }
}

#[tokio::test]
async fn record_does_not_take_a_goal_item_yet() {
    let store = Store::new().await;
    let operation = id(&store
        .open(json!({"type": "joint-filing"}))
        .await
        .expect("typed"));
    let refused = store
        .call(
            clerk(),
            "operation.record",
            json!({"operation": operation, "items": [{"kind": "goal", "key": "g", "goal": "x"}]}),
        )
        .await
        .expect_err("a goal item");
    assert!(
        refused.contains("kind_not_available")
            && refused.contains("goal records are not taken yet"),
        "{refused}"
    );
}

#[tokio::test]
async fn goal_and_word_lists_publish_like_a_source_order() {
    let store = Store::new().await;
    let words = json!({"word_list": {"version": 1, "words": [
        {"word": "filed", "means": "reached"},
        {"word": "withdrawn", "means": "abandoned"},
        {"word": "returned", "means": "sent_back"},
        {"word": "noted", "means": "none"},
    ]}});
    let published = store.define(clerk(), words.clone()).await.expect("words");
    assert_eq!(
        published["word_list_published"]["version"], 1,
        "{published}"
    );
    assert_eq!(published["goal_list_published"], Value::Null, "{published}");
    let again = store
        .define(clerk(), words)
        .await
        .expect("the same list again");
    assert_eq!(again["word_list_published"], Value::Null, "{again}");
    assert_eq!(
        again["word_list_already_published"],
        published["word_list_published"]
    );

    store
        .define(clerk(), goal_list(1, &["zoning permit"]))
        .await
        .expect("goals");
    for (document, expected) in [
        (goal_list(1, &["renewal"]), "version_conflict"),
        (goal_list(2, &["renewal", "Renewal "]), "invalid_name"),
        (goal_list(2, &["renewal", "RENEWAL"]), "duplicate_goal"),
        (goal_list(2, &[]), "goal_list lists no goal"),
        (goal_list(0, &["renewal"]), "invalid_version"),
        (
            json!({"goal_list": {"version": 1.0, "goals": [{"term": "renewal"}]}}),
            "goal_list.version must be written as a JSON integer",
        ),
        (
            json!({"word_list": {"version": 2, "words": [{"word": "filed", "means": "done"}]}}),
            "word_list:",
        ),
        (
            json!({"word_list": {"version": 2, "words": [
                {"word": "filed", "means": "reached"},
                {"word": "Filed", "means": "none"},
            ]}}),
            "duplicate_word",
        ),
    ] {
        let refused = store
            .define(clerk(), document.clone())
            .await
            .expect_err("refused");
        assert!(refused.contains(expected), "{document}: {refused}");
    }
    // Nothing refused was written: version 1 of the goal list is still the newest.
    let opened = store
        .open(json!({"goals": ["zoning permit"]}))
        .await
        .expect("version 1 holds the term");
    assert_eq!(opened["goal_list"]["version"], 1, "{opened}");
}
