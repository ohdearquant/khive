//! Operations opened with no type, the goal list and word list of a namespace, the goals an
//! operation is opened for, and what `record` takes on an operation opened with no type
//! (ADR-222 A15.1 to A15.3), against an in-memory store holding the joint filing of the
//! acceptance cases.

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

    let before = now_us();
    let opened = store
        .open(json!({
            "goals": ["zoning permit", "renewal", "zoning permit"],
            "observed_at": "2030-01-02T03:04:05Z",
        }))
        .await
        .expect("an operation opens with no type");
    let after = now_us();
    assert_eq!(opened["type"], Value::Null, "{opened}");
    assert_eq!(opened["slots"], json!([]), "{opened}");
    assert_eq!(opened["goals"], json!(["zoning permit", "renewal"]));
    assert_eq!(opened["goal_list"]["namespace"], OFFICE, "{opened}");
    assert_eq!(opened["goal_list"]["version"], 1, "{opened}");
    assert_eq!(opened["opened_at"], "2030-01-02T03:04:05.000000Z");
    assert!(
        opened["recorded_at"].is_string() && opened["recorded_at"] != opened["opened_at"],
        "{opened}"
    );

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
    // The operation keeps the time the store wrote it beside the stated one.
    let recorded: i64 = store
        .values(
            "SELECT CAST(recorded_at_us AS TEXT) AS value FROM operations WHERE operation_id = ?1",
            &operation,
        )
        .await[0]
        .parse()
        .expect("the store's time");
    assert!(
        (before..=after).contains(&recorded),
        "{before} {recorded} {after}"
    );
}

fn now_us() -> i64 {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch");
    i64::try_from(elapsed.as_micros()).expect("microseconds")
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
        assert_eq!(
            frontier.get("issuer_unmapped"),
            Some(&json!([])),
            "typed frontier exposes the empty A36 member: {frontier}"
        );
        let applied = frontier["records_applied"].take();
        frontier["operation_id"].take();
        // Each open is written at its own time.
        assert!(frontier["recorded_at"].take().is_string());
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
        (
            json!({"goals": (0..65).map(|n| format!("g{n}")).collect::<Vec<_>>()}),
            "too_many_goals",
        ),
        (
            json!({"goals": vec!["zoning permit"; 65]}),
            "was given 65 goals; one open names at most 64",
        ),
        // At the bound the goals are read against the list.
        (
            json!({"goals": (0..64).map(|n| format!("g{n}")).collect::<Vec<_>>()}),
            "unknown_goal",
        ),
    ] {
        let refused = store.open(params.clone()).await.expect_err("refused");
        assert!(refused.contains(expected), "{params}: {refused}");
    }
    assert_eq!(store.operation_count().await, "0");

    // Both reads accept an untyped operation without claiming type conformance.
    let operation = id(&store.open(json!({})).await.expect("no type, no goals"));
    let frontier = store
        .call(
            clerk(),
            "operation.frontier",
            json!({"operation": operation, "as_of": AS_OF}),
        )
        .await
        .expect("untyped frontier");
    assert_eq!(frontier["type"], Value::Null, "{frontier}");
    assert_eq!(frontier["complete"], Value::Null, "{frontier}");
    assert_eq!(frontier["items"], json!([]), "{frontier}");
    let checked = store
        .call(
            clerk(),
            "operation.check",
            json!({"operation": operation, "as_of": AS_OF}),
        )
        .await
        .expect("check reads an untyped operation");
    assert_eq!(checked["type"], Value::Null, "{checked}");
    assert_eq!(checked["type_checks"], "not_assessed", "{checked}");
    assert_eq!(checked["findings"], json!([]), "{checked}");
    store
        .call(clerk(), "operation.trace", json!({"operation": operation}))
        .await
        .expect("trace reads an untyped operation");
    store
        .call(clerk(), "operation.traces", json!({"typed": false}))
        .await
        .expect("traces reads untyped operations");

    // An act on an operation with no type names an act type, never a step; bind takes no role,
    // so it points to record.
    let refused = store
        .call(
            clerk(),
            "operation.record",
            json!({"operation": operation, "items": [{"kind": "act", "key": "k", "step": "request"}]}),
        )
        .await
        .expect_err("a step on an untyped operation");
    assert!(
        refused.contains("invalid") && refused.contains("has no step request"),
        "{refused}"
    );
    let refused = store
        .call(
            clerk(),
            "operation.bind",
            json!({"operation": operation, "slot": "applicant", "identity": person("a1")}),
        )
        .await
        .expect_err("bind takes no role");
    assert!(
        refused.contains(&format!("operation {operation} was opened with no type"))
            && refused.contains("bind with operation.record"),
        "{refused}"
    );
    assert_eq!(store.records(&operation).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_goal_record_is_read_against_the_goal_list_of_the_operations_namespace() {
    let store = Store::new().await;
    let typed = id(&store
        .open(json!({"type": "joint-filing"}))
        .await
        .expect("typed"));
    let untyped = id(&store.open(json!({})).await.expect("untyped"));
    let record = |operation: &str, goal: &str| {
        store.call(
            clerk(),
            "operation.record",
            json!({"operation": operation, "items": [
                {"kind": "goal", "key": "g", "goal": goal, "observed_at": "2030-01-02T03:04:05Z"}
            ]}),
        )
    };
    for operation in [&typed, &untyped] {
        let refused = record(operation, "zoning permit")
            .await
            .expect_err("the office publishes no goal list");
        assert!(
            refused.contains("unknown_goal")
                && refused.contains(&format!("{OFFICE} publishes none")),
            "{refused}"
        );
    }
    store
        .define(clerk(), goal_list(1, &["zoning permit"]))
        .await
        .expect("goal list");
    for operation in [&typed, &untyped] {
        let before = store.records(operation).await.len();
        let refused = record(operation, "Zoning  Permit")
            .await
            .expect_err("another spelling");
        assert!(
            refused.contains("unknown_goal")
                && refused.contains("the listed term is \"zoning permit\""),
            "{refused}"
        );
        let recorded = record(operation, "zoning permit")
            .await
            .expect("a listed goal");
        assert_eq!(recorded["recorded"][0]["replayed"], false, "{recorded}");
        let records = store.records(operation).await;
        assert_eq!(records.len(), before + 1, "{records:?}");
        assert_eq!(
            records.last(),
            Some(&format!(
                "{}|goal|g|{STATED_US}|{{\"goal\":\"zoning permit\",\"kind\":\"goal\"}}",
                before + 1
            ))
        );
    }
}

fn words() -> Value {
    json!({"word_list": {"version": 1, "words": [
        {"word": "filed", "means": "reached"},
        {"word": "withdrawn", "means": "abandoned"},
        {"word": "returned", "means": "sent_back"},
        {"word": "noted", "means": "none"},
    ]}})
}

/// A form of the office's own: the document type `site-plan`, the kind `person` and the roles
/// `applicant` and `preparer`.
fn office_form() -> Value {
    json!({
        "form_id": "SP-1",
        "revision": "2030-01",
        "title": "Site plan",
        "source": {"url": "https://forms.example/SP-1.pdf", "sha256": "5".repeat(64)},
        "document_type": {"id": "site-plan", "name": "Site plan", "origin": "applicant"},
        "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
        "terms": {"kinds": ["person"], "roles": ["applicant", "preparer"]},
        "fields": [{"name": "parcel number", "definition": "The number of the parcel.", "value_type": "text"}],
        "items": [{"label": "Parcel", "page": 1, "order": 1, "item_kind": "text",
            "relation": "states", "about": "applicant", "field": "parcel number"}]
    })
}

fn document(key: &str, document_type: &str) -> Value {
    json!({"kind": "document", "key": key, "document_type": document_type,
        "reference": format!("ref-{key}"), "digest": format!("sha256:{}", "3".repeat(64))})
}

#[tokio::test]
async fn an_operation_opened_with_no_type_records_against_the_forms_pack_and_its_word_list() {
    let store = Store::new().await;
    let loaded = store
        .call(clerk(), "forms.load", json!({"document": office_form()}))
        .await
        .expect("the office loads its form");
    assert_eq!(loaded["loaded"], true, "{loaded}");
    store.define(clerk(), words()).await.expect("word list");
    let operation = id(&store.open(json!({})).await.expect("untyped"));
    let record = |items: Value| {
        store.call(
            clerk(),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
    };

    // A slot named by the caller holds any number of identities; a fact is taken on a field
    // the forms pack has not loaded; `about` names a document recorded before it.
    let recorded = record(json!([
        {"kind": "binding", "key": "b1", "slot": "applicant", "identity": person("a1"), "role": "applicant"},
        {"kind": "binding", "key": "b2", "slot": "applicant", "identity": person("a2"),
            "role": "applicant", "qualifier": "additional"},
        document("d1", "site-plan"),
        {"kind": "fact", "key": "f1", "field": "a field nobody loaded", "value": "x"},
        {"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "o1", "word": "returned", "about": ["d1"]},
        {"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "o2", "word": "noted"},
    ]))
    .await
    .expect("the items of an untyped operation");
    assert_eq!(
        recorded["recorded"].as_array().map(Vec::len),
        Some(6),
        "{recorded}"
    );
    let records = store.records(&operation).await;
    assert_eq!(records.len(), 6, "{records:?}");
    assert!(
        records[0].starts_with("1|binding|b1|")
            && records[0].contains("\"role\":\"applicant\"")
            && !records[0].contains("qualifier"),
        "{records:?}"
    );
    assert!(
        records[1].contains("\"qualifier\":\"additional\""),
        "{records:?}"
    );
    assert!(
        records[4].starts_with("5|observation|o1|") && records[4].contains("\"about\":[\"d1\"]"),
        "{records:?}"
    );
    assert!(
        records[5].starts_with("6|observation|o2|") && !records[5].contains("about"),
        "{records:?}"
    );

    // `about` may name a document recorded earlier in the same call, and a document names the
    // form of its type it was made on.
    let mut on_form = document("d2", "site-plan");
    on_form["form"] = json!("SP-1");
    on_form["revision"] = json!("2030-01");
    record(json!([
        on_form,
        {"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "o3", "word": "returned", "about": ["d2", "d1"]},
    ]))
    .await
    .expect("about names a document recorded earlier in the call");
    assert_eq!(store.records(&operation).await.len(), 8);

    for (items, expected) in [
        (
            json!([{"kind": "binding", "key": "r", "slot": "x", "identity": person("a3")}]),
            "names the role of its identity",
        ),
        (
            json!([{"kind": "binding", "key": "r", "slot": "x", "identity": person("a3"), "role": "witness"}]),
            "unknown_role",
        ),
        (
            json!([{"kind": "binding", "key": "r", "slot": "x",
                "identity": {"kind": "parcel", "key": "p1"}, "role": "applicant"}]),
            "unknown_kind",
        ),
        (
            json!([{"kind": "binding", "key": "r", "slot": "applicant", "identity": person("a1"), "role": "applicant"}]),
            "identity_already_bound",
        ),
        (
            json!([{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "r", "word": "closed"}]),
            "unknown_word",
        ),
        (
            json!([{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "r", "word": "Returned"}]),
            "the listed word is \"returned\"",
        ),
        (
            json!([{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "r", "word": "noted", "about": ["d1"]}]),
            "\"noted\" means none",
        ),
        (
            json!([{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "r", "word": "returned", "about": ["f1"]}]),
            "unknown_record",
        ),
        (
            json!([{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "r", "word": "returned", "about": ["nothing"]}]),
            "unknown_record",
        ),
        // about names at most 64 keys of at most 512 bytes; 64 keys pass the bound and are
        // looked up.
        (
            json!([{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "r", "word": "returned",
                "about": (0..65).map(|n| format!("k{n}")).collect::<Vec<_>>()}]),
            "items[0].about names 65 records; an observation names at most 64",
        ),
        (
            json!([{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "r", "word": "returned",
                "about": ["k".repeat(513)]}]),
            "about_too_large",
        ),
        (
            json!([{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "r", "word": "returned",
                "about": ["d1", "k".repeat(513)]}]),
            "items[0].about[1] is 513 bytes; a record key named in about holds at most 512",
        ),
        (
            json!([{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "r", "word": "returned",
                "about": (0..64).map(|n| format!("k{n}")).collect::<Vec<_>>()}]),
            "about names k0, which is no act or document record",
        ),
        (
            json!([{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "r", "word": "filed", "check": "c"}]),
            "a check is declared by a type",
        ),
        (
            json!([{"kind": "variant", "key": "r", "variant": "v"}]),
            "a variant is a variant of a type",
        ),
        (
            json!([document("r", "deed")]),
            "is not loaded in the forms pack of local, where operation",
        ),
        (
            json!([{"kind": "document", "key": "r", "document_type": "site-plan", "form": "SP-9",
                "reference": "ref-r", "digest": format!("sha256:{}", "3".repeat(64))}]),
            "form_not_in_type",
        ),
        // A refusal inside the write keeps out the items before it.
        (
            json!([
                {"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "o4", "word": "noted"},
                {"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "o5", "word": "returned", "about": ["missing"]},
            ]),
            "unknown_record",
        ),
    ] {
        let refused = record(items.clone()).await.expect_err("refused");
        assert!(refused.contains(expected), "{items}: {refused}");
    }
    assert_eq!(store.records(&operation).await.len(), 8);
}

/// A15.3: an act on an operation opened with no type gives its act type and the slot or role it
/// was done by, and may name the document it was done on; it is placed on no step. The records
/// of one call may carry one change key, kept in each record's bytes.
#[tokio::test]
async fn an_act_on_an_operation_opened_with_no_type_names_its_act_type_and_who_did_it() {
    let store = Store::new().await;
    store
        .call(clerk(), "forms.load", json!({"document": office_form()}))
        .await
        .expect("the office loads its form");
    let operation = id(&store.open(json!({})).await.expect("untyped"));
    let record = |items: Value| {
        store.call(
            clerk(),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
    };
    record(json!([
        {"kind": "binding", "key": "b1", "slot": "applicant", "identity": person("a1"), "role": "applicant"},
        document("d1", "site-plan"),
    ]))
    .await
    .expect("a binding and a document");

    let recorded = record(json!([
        {"kind": "act", "key": "a1", "act_type": "submit", "by": "applicant",
            "identity": person("a1"), "document": "d1", "change": "c1"},
        {"kind": "act", "key": "a2", "act_type": "prepare", "role": "preparer",
            "document_type": "site-plan", "change": "c1"},
        {"kind": "fact", "key": "f1", "field": "parcel number", "value": "17", "change": "c1"},
    ]))
    .await
    .expect("acts by act type");
    assert!(
        recorded["recorded"]
            .as_array()
            .is_some_and(|entries| entries.iter().all(|entry| entry.get("steps").is_none())),
        "{recorded}"
    );
    let records = store.records(&operation).await;
    assert_eq!(records.len(), 5, "{records:?}");
    assert!(
        records[2].starts_with("3|act|a1|")
            && records[2].contains("\"placed\":{\"act_type\":\"submit\",\"by\":\"applicant\"}")
            && records[2].contains("\"document\":\"d1\"")
            && records[2].contains("\"change\":\"c1\"")
            && !records[2].contains("\"step"),
        "{records:?}"
    );
    assert!(
        records[3].contains("\"placed\":{\"act_type\":\"prepare\",\"role\":\"preparer\"}")
            && records[3].contains("\"document_type\":\"site-plan\""),
        "{records:?}"
    );
    assert!(
        records[4].starts_with("5|fact|f1|") && records[4].contains("\"change\":\"c1\""),
        "{records:?}"
    );
    assert!(!records[0].contains("change"), "{records:?}");

    // A retry with the same change replays; with another change it is a different item.
    let replay = record(json!([
        {"kind": "fact", "key": "f1", "field": "parcel number", "value": "17", "change": "c1"},
    ]))
    .await
    .expect("replay");
    assert_eq!(replay["recorded"][0]["replayed"], true, "{replay}");

    let act = |fields: Value| {
        let mut item = json!({"kind": "act", "key": "r", "act_type": "submit"});
        for (name, value) in fields.as_object().expect("fields") {
            item[name] = value.clone();
        }
        item
    };
    for (items, expected) in [
        (
            json!([{"kind": "fact", "key": "f1", "field": "parcel number", "value": "17", "change": "c2"}]),
            "caller_key_conflict",
        ),
        (
            json!([
                {"kind": "fact", "key": "f2", "field": "x", "value": 1, "change": "c1"},
                {"kind": "fact", "key": "f3", "field": "x", "value": 2, "change": "c2"},
            ]),
            "carries the same change key",
        ),
        (
            json!([act(json!({}))]),
            "exactly one of by (a slot) and role",
        ),
        (
            json!([act(json!({"by": "applicant", "role": "applicant"}))]),
            "exactly one of by (a slot) and role",
        ),
        (
            json!([act(json!({"by": "applicant", "step": "submit"}))]),
            "step or act_type, not both",
        ),
        (
            json!([act(
                json!({"by": "applicant", "document": "d1", "document_type": "site-plan"})
            )]),
            "not both",
        ),
        (
            json!([{"kind": "act", "key": "r", "by": "applicant"}]),
            "needs step or act_type",
        ),
        (json!([act(json!({"by": "owner"}))]), "act_slot_unbound"),
        (
            json!([act(json!({"by": "applicant", "identity": person("a9")}))]),
            "act_identity_unbound",
        ),
        (json!([act(json!({"role": "witness"}))]), "unknown_role"),
        (
            json!([act(
                json!({"role": "applicant", "identity": {"kind": "parcel", "key": "p"}})
            )]),
            "unknown_kind",
        ),
        (
            json!([act(json!({"by": "applicant", "document": "b1"}))]),
            "unknown_record",
        ),
        (
            json!([act(json!({"by": "applicant", "document_type": "deed"}))]),
            "is not loaded in the forms pack of local",
        ),
    ] {
        let refused = record(items.clone()).await.expect_err("refused");
        assert!(refused.contains(expected), "{items}: {refused}");
    }
    assert_eq!(store.records(&operation).await.len(), 5);
}

#[tokio::test]
async fn words_come_from_the_namespace_the_operation_is_written_in_and_typed_records_take_none_of_the_untyped_fields(
) {
    let store = Store::new().await;
    store
        .define(author(), words())
        .await
        .expect("the type namespace publishes a word list");
    let operation = id(&store.open(json!({})).await.expect("untyped"));
    let refused = store
        .call(
            clerk(),
            "operation.record",
            json!({"operation": operation, "items": [{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "o", "word": "filed"}]}),
        )
        .await
        .expect_err("the office publishes no word list");
    assert!(
        refused.contains("unknown_word") && refused.contains(&format!("{OFFICE} publishes none")),
        "{refused}"
    );

    // An actor writing in another namespace is refused before anything is read for it.
    let other = RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("type-author".to_owned()),
        visible_namespaces: vec![OFFICE.to_owned()],
        ..Default::default()
    };
    let refused = store
        .call(
            other,
            "operation.record",
            json!({"operation": operation, "namespace": TYPES, "items": [{"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "o", "word": "filed"}]}),
        )
        .await
        .expect_err("another namespace");
    assert!(
        refused.contains("operation_not_in_write_namespace"),
        "{refused}"
    );

    let typed = id(&store
        .open(json!({"type": "joint-filing"}))
        .await
        .expect("typed"));
    let before = store.records(&typed).await;
    for (item, expected) in [
        (
            json!({"kind": "binding", "key": "b", "slot": "preparer", "identity": person("p"), "role": "applicant"}),
            "takes no role or qualifier",
        ),
        (
            json!({"kind": "observation", "observed_at": "2030-01-02T03:04:05Z", "producer": "registry", "key": "o", "word": "filed", "about": ["x"]}),
            "about is taken only on an operation opened with no type",
        ),
    ] {
        let refused = store
            .call(
                clerk(),
                "operation.record",
                json!({"operation": typed, "items": [item]}),
            )
            .await
            .expect_err("refused on a typed operation");
        assert!(refused.contains(expected), "{item}: {refused}");
    }
    assert_eq!(store.records(&typed).await, before);
    assert_eq!(store.records(&operation).await, Vec::<String>::new());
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
            "word_list.words[0].means: unknown variant `done`",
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

#[tokio::test]
async fn namespace_lists_accept_the_limits_and_refuse_oversized_publications() {
    const MAX_ENTRIES: usize = 1024;
    const MAX_BYTES: usize = 262_144;
    let store = Store::new().await;
    for (kind, entries, name) in [
        ("goal_list", "goals", "term"),
        ("word_list", "words", "word"),
    ] {
        let entry = |text: String| {
            if kind == "goal_list" {
                json!({(name): text})
            } else {
                json!({(name): text, "means": "none"})
            }
        };
        let list = |version, rows| json!({(kind): {"version": version, (entries): rows}});
        let published = format!("{kind}_published");

        let mut rows: Vec<_> = (0..MAX_ENTRIES)
            .map(|i| entry(format!("item-{i}")))
            .collect();
        let at_count = store
            .define(clerk(), list(1, rows.clone()))
            .await
            .expect("entry limit is inclusive");
        assert_eq!(at_count[&published]["version"], 1);
        rows.push(entry("one-more-item".to_owned()));
        let refused = store
            .define(clerk(), list(2, rows))
            .await
            .expect_err("entry limit enforced");
        assert!(
            refused.contains("namespace_list_too_many_entries"),
            "{refused}"
        );
        assert!(refused.contains("1024"), "{refused}");

        let empty = list(2, vec![entry(String::new())]);
        let overhead = serde_json::to_vec(&empty[kind]).unwrap().len();
        let text = "x".repeat(MAX_BYTES - overhead);
        let refused = store
            .define(clerk(), list(2, vec![entry(format!("{text}x"))]))
            .await
            .expect_err("byte limit enforced");
        assert!(refused.contains("namespace_list_too_large"), "{refused}");
        assert!(refused.contains("262144 bytes"), "{refused}");

        // Both refusals targeted this version. Publishing it now proves neither took the key.
        let at_size = store
            .define(clerk(), list(2, vec![entry(text)]))
            .await
            .expect("byte limit is inclusive and refused versions were not written");
        assert_eq!(at_size[&published]["version"], 2);
    }
}

/// Imported bindings keep the source role spelling and match destination Forms wording.
#[tokio::test]
async fn imported_untyped_binding_matches_destination_role_punctuation() {
    let source = Store::new().await;
    let destination = Store::new().await;
    // Separate runtimes have separate local namespaces.
    let destination_identity = clerk();

    for (store, identity, role) in [
        (&source, clerk(), "court clerk"),
        (&destination, destination_identity.clone(), "court-clerk"),
    ] {
        let certificate = json!({"form_id":"CERT", "revision":"1", "title":"Certificate",
            "source":{"url":"https://forms.example/cert.pdf", "sha256":"1".repeat(64)},
            "document_type":{"id":"certificate", "name":"Certificate", "origin":"third_party", "issuer_class":"court"},
            "terms":{"kinds":["person"], "roles":[{"name":role, "issuer_classes":["court"]}]}});
        let application = json!({"form_id":"APP", "revision":"1", "title":"Application",
            "source":{"url":"https://forms.example/app.pdf", "sha256":"2".repeat(64)},
            "document_type":{"id":"application", "name":"Application", "origin":"applicant"},
            "items":[{"label":"Certificate", "page":1, "order":1, "item_kind":"attachment",
                "relation":"requires", "filled_by":"applicant", "document_type":"certificate", "necessity":"required"}]});
        for document in [certificate, application] {
            store
                .call(
                    identity.clone(),
                    "forms.load",
                    json!({"document": document}),
                )
                .await
                .expect("load namespace forms");
        }
    }

    let mut operations = Vec::new();
    for issuer in ["court-1", "unrelated"] {
        let operation = id(&source.open(json!({})).await.expect("open untyped"));
        source.call(clerk(), "operation.record", json!({"operation":operation, "items":[
            {"kind":"binding", "key":"clerk", "slot":"clerk", "role":"court clerk", "identity":person("court-1")},
            {"kind":"document", "key":"certificate", "document_type":"certificate", "reference":"copy",
                "digest":format!("sha256:{}", "3".repeat(64)), "issued_by":person(issuer)}
        ]})).await.expect("record source binding and document");
        let records = source.records(&operation).await;
        assert!(
            records[0].contains("\"role\":\"court clerk\""),
            "{records:?}"
        );
        operations.push(operation);
    }
    let exported = source
        .call(
            clerk(),
            "operation.export_records",
            json!({"ids":operations}),
        )
        .await
        .expect("export source records");
    destination
        .call(
            destination_identity.clone(),
            "operation.import_records",
            json!({"document":exported}),
        )
        .await
        .expect("import without validating source role spelling against destination Forms");

    let terms = destination
        .call(destination_identity.clone(), "forms.terms", json!({}))
        .await
        .expect("destination terms");
    let roles = terms["terms"]["roles"].as_array().unwrap();
    assert!(roles.iter().any(|role| role["name"] == "court-clerk" && role["issuer_classes"] == json!(["court"])), "{terms}");
    assert!(
        !roles.iter().any(|role| role["name"] == "court clerk"),
        "{terms}"
    );
    for (index, operation) in operations.iter().enumerate() {
        let frontier = destination
            .call(
                destination_identity.clone(),
                "operation.frontier",
                json!({"operation":operation, "forms":["APP"], "as_of":AS_OF}),
            )
            .await
            .expect("destination frontier");
        assert_eq!(frontier["issuer_unmapped"], json!([]), "{frontier}");
        let missing: Vec<_> = frontier["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| {
                item["kind"] == "document_missing" && item["document_type"] == "certificate"
            })
            .collect();
        if index == 0 {
            assert!(
                missing.is_empty(),
                "matching issuer must satisfy the line: {frontier}"
            );
        } else {
            assert_eq!(
                missing.len(),
                1,
                "unrelated issuer must not satisfy the line: {frontier}"
            );
            assert_eq!(
                missing[0]["supplier"]["roles"][0]["role"], "court-clerk",
                "{frontier}"
            );
            assert_eq!(
                missing[0]["supplier"]["roles"][0]["identities"],
                json!([person("court-1")]),
                "{frontier}"
            );
            assert_eq!(
                missing[0]["unattested"][0]["issued_by"],
                person("unrelated"),
                "{frontier}"
            );
        }
    }
}

/// Untyped frontier roots are the union of applied-document forms and explicitly named forms;
/// the operation cut does not select an old Forms revision.
#[tokio::test]
async fn untyped_frontier_reads_named_forms_and_the_selected_history() {
    let store = Store::new().await;
    for (form, revision, sha) in [
        ("first", "r1", "1"),
        ("second", "r1", "2"),
        ("first", "r2", "3"),
    ] {
        let document = json!({
            "form_id": form, "revision": revision, "title": form,
            "source": {"url": format!("https://forms.example/{form}/{revision}.pdf"), "sha256": sha.repeat(64)},
            "document_type": {"id": "untyped-packet", "name": "Untyped packet", "origin": "applicant"},
            "items": []
        });
        store
            .call(clerk(), "forms.load", json!({"document": document}))
            .await
            .expect("load form");
    }
    let operation = id(&store.open(json!({})).await.expect("open untyped"));
    let cutoff = (chrono::Utc::now() + chrono::Duration::days(1)).to_rfc3339();
    let observed = (chrono::Utc::now() + chrono::Duration::days(2)).to_rfc3339();
    store.call(clerk(), "operation.record", json!({"operation": operation, "items": [{
        "kind": "document", "key": "doc", "document_type": "untyped-packet", "form": "first",
        "revision": "r1", "reference": "copy", "digest": format!("sha256:{}", "4".repeat(64)),
        "observed_at": observed
    }]})).await.expect("record form");
    let read = |extra: Value| {
        let mut args = json!({"operation": operation});
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        store.call(clerk(), "operation.frontier", args)
    };
    let current = read(json!({"as_of": AS_OF})).await.expect("read root");
    assert_eq!(
        current["form_revisions"],
        json!([{"form":"first", "revision":"r2"}]),
        "{current}"
    );
    let union = read(json!({"as_of": AS_OF, "forms": ["second"]}))
        .await
        .expect("add explicit root");
    assert_eq!(
        union["form_revisions"],
        json!([{"form":"first", "revision":"r2"}, {"form":"second", "revision":"r1"}]),
        "{union}"
    );
    let before = read(json!({"as_of": cutoff}))
        .await
        .expect("cut before document");
    assert_eq!(before["form_revisions"], json!([]), "{before}");
    let recorded = read(json!({"as_of": cutoff, "basis": "recorded"}))
        .await
        .expect("recorded cutoff includes the already-written future observation");
    assert_eq!(
        recorded["form_revisions"],
        json!([{"form":"first", "revision":"r2"}]),
        "{recorded}"
    );
    let refused = read(json!({"forms": ["first@r1"]}))
        .await
        .expect_err("revision selector refused");
    assert!(
        refused.contains("forms[0] must be a non-empty form ID without a revision"),
        "{refused}"
    );
}

/// `forms` names the roots of a frontier read without a type; a typed operation refuses it.
#[tokio::test]
async fn a_typed_frontier_refuses_forms() {
    let store = Store::new().await;
    let opened = store
        .open(json!({
            "type": "joint-filing",
            "bindings": {
                "applicant": [person("a1"), person("a2")],
                "office": {"kind": "office", "key": "registry"},
                "preparer": person("preparer-1"),
            },
        }))
        .await
        .expect("a typed operation opens");
    let refused = store
        .call(
            clerk(),
            "operation.frontier",
            json!({"operation": id(&opened), "as_of": AS_OF, "forms": ["first"]}),
        )
        .await
        .expect_err("forms on a typed frontier");
    assert!(
        refused.contains("forms is only accepted for an operation opened with no type"),
        "{refused}"
    );
}

/// The whole-read limits of a frontier read without a type, through the verb, at and over each
/// boundary (A32.7): over a limit the read is refused `untyped_frontier_too_large`, naming the
/// count and the limit, and gives no reply; at the limit the read answers.
#[tokio::test]
async fn untyped_frontier_limits_answer_at_the_boundary_and_refuse_over_it() {
    let store = Store::new().await;
    for index in 0..=1_000usize {
        let document = json!({
            "form_id": format!("limit-{index:04}"), "revision": "1", "title": format!("Limit {index}"),
            "source": {"url": format!("https://forms.example/limit-{index:04}.pdf"), "sha256": format!("{index:064x}")},
            "document_type": {"id": format!("limit-type-{index:04}"), "name": format!("Limit type {index}"), "origin": "applicant"},
            "items": []
        });
        store
            .call(clerk(), "forms.load", json!({"document": document}))
            .await
            .expect("load form");
    }
    let frontier = |args: Value| store.call(clerk(), "operation.frontier", args);

    // Explicit form ids: 1,000 are read; 1,001 are refused before any form is read.
    let named = id(&store.open(json!({})).await.expect("open untyped"));
    let at =
        frontier(json!({"operation": named, "as_of": AS_OF, "forms": vec!["limit-0000"; 1_000]}))
            .await
            .expect("1,000 form ids are within the limit");
    assert_eq!(
        at["form_revisions"],
        json!([{"form": "limit-0000", "revision": "1"}]),
        "{at}"
    );
    let over =
        frontier(json!({"operation": named, "as_of": AS_OF, "forms": vec!["limit-0000"; 1_001]}))
            .await
            .expect_err("1,001 form ids are over the limit");
    assert!(over.contains("untyped_frontier_too_large"), "{over}");
    assert!(
        over.contains("forms has 1001 entries; the limit is 1000"),
        "{over}"
    );

    // Document types visited: 1,000 are read; the 1,001st is refused.
    let visited = id(&store.open(json!({})).await.expect("open untyped"));
    let documents: Vec<Value> = (0..1_000usize)
        .map(|index| document(&format!("d{index:04}"), &format!("limit-type-{index:04}")))
        .collect();
    store
        .call(
            clerk(),
            "operation.record",
            json!({"operation": visited, "items": documents}),
        )
        .await
        .expect("record 1,000 documents");
    let at = frontier(json!({"operation": visited, "as_of": AS_OF}))
        .await
        .expect("1,000 document types are within the limit");
    assert_eq!(
        at["form_revisions"].as_array().map(Vec::len),
        Some(1_000),
        "{}",
        at["form_revisions"]
    );
    store
        .call(
            clerk(),
            "operation.record",
            json!({"operation": visited, "items": [document("d1000", "limit-type-1000")]}),
        )
        .await
        .expect("record the 1,001st document");
    let over = frontier(json!({"operation": visited, "as_of": AS_OF}))
        .await
        .expect_err("1,001 document types are over the limit");
    assert!(over.contains("untyped_frontier_too_large"), "{over}");
    assert!(
        over.contains("1001 document types visited; the limit is 1000"),
        "{over}"
    );
}

#[tokio::test]
async fn untyped_frontier_matches_padded_and_unpadded_field_ids() {
    let store = Store::new().await;
    store.call(clerk(), "forms.load", json!({"document": {
        "form_id":"padded-field", "revision":"1", "title":"Padded field",
        "source":{"url":"https://forms.example/padded.pdf", "sha256":"a".repeat(64)},
        "terms":{"kinds":["person"], "roles":["applicant"]},
        "subjects":[{"id":"applicant", "kind":"person", "role":"applicant"}],
        "fields":[{"name":"applicant name", "definition":"Name of applicant", "value_type":"text"}],
        "items":[{"label":"Name", "page":1, "order":1, "item_kind":"text", "about":"applicant", "filled_by":"applicant", "field":"applicant name", "necessity":"required"}]
    }})).await.expect("load form");
    let fields = store
        .call(
            clerk(),
            "forms.resolve",
            json!({
                "text":"applicant name", "types":["field"], "min_rung":"exact"
            }),
        )
        .await
        .expect("resolve field");
    let field_id = fields["hits"][0]["id"].as_str().expect("field id");
    let padded = format!(" \t{field_id}\n ");
    let mut missing_counts = Vec::new();
    for field in [None, Some(field_id), Some(padded.as_str())] {
        let operation = id(&store.open(json!({})).await.expect("open untyped"));
        let mut items = vec![
            json!({"kind":"binding", "key":"bind", "slot":"applicant", "role":"applicant", "identity":person("a")}),
        ];
        if let Some(field) = field {
            items.push(json!({"kind":"fact", "key":"name", "field":field, "value":"Ada", "identity":person("a")}));
        }
        store
            .call(
                clerk(),
                "operation.record",
                json!({"operation":operation, "items":items}),
            )
            .await
            .expect("record binding and optional fact");
        let reply = store
            .call(
                clerk(),
                "operation.frontier",
                json!({
                    "operation":operation, "forms":["padded-field"], "as_of":AS_OF
                }),
            )
            .await
            .expect("frontier");
        missing_counts.push(
            reply["items"]
                .as_array()
                .expect("frontier items")
                .iter()
                .filter(|item| item["kind"] == "value_missing" && item["field"] == "applicant name")
                .count(),
        );
    }
    // No fact is the control: either spelling of the field ID supplies the required line.
    assert_eq!(missing_counts, [1, 0, 0]);
}

/// A current form checks facts for each identity in applying-binding order.
#[tokio::test]
async fn untyped_frontier_checks_the_selected_binding_rows_and_facts() {
    let store = Store::new().await;
    let document = json!({
        "form_id":"untyped-values", "revision":"1", "title":"Values",
        "source":{"url":"https://forms.example/values.pdf", "sha256":"8".repeat(64)},
        "document_type":{"id":"untyped-values-type", "name":"Values", "origin":"applicant"},
        "terms":{"kinds":["person"], "roles":["applicant"]},
        "subjects":[{"id":"applicant", "kind":"person", "role":"applicant", "repeats":2}],
        "fields":[{"name":"full name", "definition":"Name of an applicant", "value_type":"text"},
                  {"name":"gate", "definition":"Whether names are needed", "value_type":"choice", "aliases":["gate alias"], "values":[{"name":"yes", "definition":"Names required"}, {"name":"no", "definition":"Names optional"}]}],
        "items":[{"label":"Name", "page":1, "order":1, "item_kind":"text", "about":"applicant", "filled_by":"applicant", "field":"full name", "necessity":"optional"},
                 {"label":"Gate", "page":1, "order":2, "item_kind":"text", "about":"applicant", "filled_by":"applicant", "field":"gate", "necessity":"optional"}],
        "rules":[{"text":"When gate is answered, names are required", "page":1, "depends_on":[{"field":"gate", "value":"yes"}], "enables":[{"item":"Name"}], "necessity":"required"}]
    });
    store
        .call(clerk(), "forms.load", json!({"document":document}))
        .await
        .expect("load form");
    store.call(clerk(), "forms.load", json!({"document": {
        "form_id":"gate", "revision":"1", "title":"A form sharing a field name",
        "source":{"url":"https://forms.example/gate.pdf", "sha256":"9".repeat(64)},
        "document_type":{"id":"gate-form", "name":"Gate form", "origin":"applicant"}, "items":[]
    }})).await.expect("load same-name form");
    let fields = store
        .call(
            clerk(),
            "forms.resolve",
            json!({"text":"gate", "types":["field"], "min_rung":"exact"}),
        )
        .await
        .expect("resolve field ID");
    let gate_id = fields["hits"][0]["id"]
        .as_str()
        .expect("field ID")
        .to_owned();
    let alternate_gate_id = gate_id.to_uppercase().replace('-', "");
    let operation = id(&store.open(json!({})).await.expect("open untyped"));
    store.call(clerk(), "operation.record", json!({"operation":operation,"items":[
        {"kind":"binding", "key":"a", "slot":"applicant", "role":"applicant", "identity":person("a")},
        {"kind":"binding", "key":"b", "slot":"applicant", "role":"applicant", "identity":person("b")},
        {"kind":"fact", "key":"a-name", "field":"full name", "value":"Ada", "identity":person("a")},
        {"kind":"fact", "key":"gate-old", "field":"gate", "value":"no", "identity":person("a")},
        {"kind":"fact", "key":"gate-alias", "field":"GATE---ALIAS", "value":"no", "identity":person("a")},
        {"kind":"fact", "key":"gate-uuid-alt", "field":alternate_gate_id, "value":"no", "identity":person("a")},
        {"kind":"fact", "key":"gate-uuid", "field":gate_id, "value":"yes", "identity":person("a")},
        {"kind":"fact", "key":"unknown", "field":"11111111-1111-4111-8111-111111111111", "value":"unknown"}
    ]})).await.expect("bindings and fact");
    let reply = store
        .call(
            clerk(),
            "operation.frontier",
            json!({"operation":operation,"forms":["untyped-values"],"as_of":AS_OF}),
        )
        .await
        .expect("frontier");
    let missing: Vec<&Value> = reply["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["kind"] == "value_missing")
        .collect();
    assert_eq!(missing.len(), 1, "{reply}");
    assert_eq!(missing[0]["field"], "full name", "{reply}");
    assert_eq!(missing[0]["line"]["row"], 2, "{reply}");
    assert_eq!(missing[0]["line"]["necessity"], "required", "{reply}");
    assert_eq!(missing[0]["identity"]["key"], "b", "{reply}");
    assert_eq!(reply["assessment"]["type"], "not_assessed", "{reply}");
    assert_eq!(reply["assessment"]["forms"], "incomplete", "{reply}");
    assert!(
        reply["forms_uncertainty"]
            .as_array()
            .unwrap()
            .iter()
            .any(|form| form["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|reason| reason["kind"] == "unresolved_answers")),
        "{reply}"
    );
}

#[tokio::test]
async fn untyped_frontier_reports_unanswered_choice_options_as_one_missing_value() {
    let store = Store::new().await;
    store.call(clerk(), "forms.load", json!({"document":{
        "form_id":"untyped-choice", "revision":"1", "title":"Choice form",
        "source":{"url":"https://forms.example/choice.pdf", "sha256":"c".repeat(64)},
        "document_type":{"id":"untyped-choice-type", "name":"Choice form", "origin":"applicant"},
        "terms":{"kinds":["person"], "roles":["applicant"]},
        "subjects":[{"id":"applicant", "kind":"person", "role":"applicant"}],
        "fields":[{"name":"response", "definition":"The response selected", "value_type":"choice", "values":[{"name":"yes", "definition":"Yes"}, {"name":"no", "definition":"No"}]}],
        "items":[
            {"label":"Yes", "page":1, "order":1, "item_kind":"choice", "about":"applicant", "filled_by":"applicant", "field":"response", "value":"yes", "necessity":"one_of", "group":"response"},
            {"label":"No", "page":1, "order":2, "item_kind":"choice", "about":"applicant", "filled_by":"applicant", "field":"response", "value":"no", "necessity":"one_of", "group":"response"}
        ]
    }})).await.expect("load choice form");
    let operation = id(&store.open(json!({})).await.expect("open untyped"));
    store.call(clerk(), "operation.record", json!({"operation":operation, "items":[{"kind":"binding", "key":"bind", "slot":"applicant", "role":"applicant", "identity":person("a")}]})).await.expect("bind applicant");
    let reply = store
        .call(
            clerk(),
            "operation.frontier",
            json!({"operation":operation, "forms":["untyped-choice"], "as_of":AS_OF}),
        )
        .await
        .expect("choice frontier");
    let missing: Vec<&Value> = reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "value_missing")
        .collect();
    assert_eq!(missing.len(), 1, "{reply}");
    assert!(missing[0]["field"].is_null(), "{reply}");
    assert_eq!(missing[0]["subject"], "applicant", "{reply}");
    assert_eq!(
        missing[0]["alternatives"].as_array().unwrap().len(),
        2,
        "{reply}"
    );
    assert!(
        missing[0]["alternatives"]
            .as_array()
            .unwrap()
            .iter()
            .all(|option| option["field"].is_null()),
        "{reply}"
    );
    assert_eq!(missing[0]["line"]["necessity"], "one_of", "{reply}");
    assert_eq!(
        missing[0]["line"]["items"].as_array().unwrap().len(),
        2,
        "{reply}"
    );
}

#[tokio::test]
async fn untyped_value_group_with_two_subjects_stays_one_alternative_set() {
    let store = Store::new().await;
    store.call(clerk(), "forms.load", json!({"document":{
        "form_id":"mixed-group", "revision":"1", "title":"Mixed group",
        "source":{"url":"https://forms.example/mixed.pdf", "sha256":"d".repeat(64)},
        "document_type":{"id":"mixed-group-type", "name":"Mixed group", "origin":"applicant"},
        "terms":{"kinds":["person"], "roles":["first", "second"]},
        "subjects":[{"id":"first", "kind":"person", "role":"first"},{"id":"second", "kind":"person", "role":"second"}],
        "fields":[{"name":"first response", "definition":"First response", "value_type":"text"},{"name":"second response", "definition":"Second response", "value_type":"text"}],
        "items":[
            {"label":"First", "page":1, "order":1, "item_kind":"text", "about":"first", "filled_by":"first", "field":"first response", "necessity":"one_of", "group":"responses"},
            {"label":"Second", "page":1, "order":2, "item_kind":"text", "about":"second", "filled_by":"second", "field":"second response", "necessity":"one_of", "group":"responses"}
        ]
    }})).await.expect("load mixed group");
    let operation = id(&store.open(json!({})).await.expect("open untyped"));
    store.call(clerk(), "operation.record", json!({"operation":operation,"items":[
        {"kind":"binding", "key":"a", "slot":"first", "role":"first", "identity":person("a")},
        {"kind":"binding", "key":"b", "slot":"second", "role":"second", "identity":person("b")}
    ]})).await.expect("bind both subjects");
    let read = || {
        store.call(
            clerk(),
            "operation.frontier",
            json!({"operation":operation, "forms":["mixed-group"], "as_of":AS_OF}),
        )
    };
    let absent = read().await.expect("missing group");
    let groups: Vec<&Value> = absent["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "value_missing")
        .collect();
    assert_eq!(groups.len(), 1, "{absent}");
    assert!(groups[0]["subject"].is_null(), "{absent}");
    assert_eq!(groups[0]["alternatives"][0]["subject"], "first", "{absent}");
    assert_eq!(
        groups[0]["alternatives"][1]["subject"], "second",
        "{absent}"
    );
    assert_eq!(
        groups[0]["alternatives"][0]["field"], "first response",
        "{absent}"
    );
    assert_eq!(
        groups[0]["alternatives"][1]["field"], "second response",
        "{absent}"
    );
    let suppliers = absent["groups"].as_array().unwrap();
    assert_eq!(suppliers.len(), 2, "{absent}");
    assert!(suppliers
        .iter()
        .any(|group| group["supplier"]["slot"] == "first"));
    assert!(suppliers
        .iter()
        .any(|group| group["supplier"]["slot"] == "second"));
    assert!(
        suppliers
            .iter()
            .all(|group| group["items"][0]["alternatives"] == groups[0]["alternatives"]),
        "{absent}"
    );
    store.call(clerk(), "operation.record", json!({"operation":operation,"items":[{"kind":"fact", "key":"answer", "field":"first response", "value":"yes", "identity":person("a")}]})).await.expect("answer one alternative");
    let satisfied = read().await.expect("group satisfied");
    assert!(
        !satisfied["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "value_missing"),
        "{satisfied}"
    );
}

/// The untyped frontier follows missing document types across three hops.
#[tokio::test]
async fn untyped_frontier_recurses_through_missing_document_forms() {
    let store = Store::new().await;
    for (form, document_type, required, sha) in [
        ("chain-c", "chain-c", None, "1"),
        ("chain-b", "chain-b", Some("chain-c"), "2"),
        ("chain-a", "chain-a", Some("chain-b"), "3"),
        ("chain-root", "chain-root", Some("chain-a"), "4"),
    ] {
        let items = required
            .map(|required| {
                vec![json!({
                    "label":format!("Need {required}"), "page":1, "order":1,
                    "item_kind":"attachment", "relation":"requires", "about":"applicant",
                    "filled_by":"applicant", "document_type":required, "necessity":"required"
                })]
            })
            .unwrap_or_default();
        let document = json!({"form_id":form, "revision":"1", "title":form,
            "source":{"url":format!("https://forms.example/{form}.pdf"), "sha256":sha.repeat(64)},
            "document_type":{"id":document_type, "name":document_type, "origin":"third_party"},
            "terms":{"kinds":["person"], "roles":["applicant"]},
            "subjects":[{"id":"applicant", "kind":"person", "role":"applicant"}], "items":items});
        store
            .call(clerk(), "forms.load", json!({"document":document}))
            .await
            .expect("load chain form");
    }
    let operation = id(&store.open(json!({})).await.expect("open untyped"));
    store.call(clerk(), "operation.record", json!({"operation":operation, "items":[
        {"kind":"binding", "key":"bind", "slot":"applicant", "role":"applicant", "identity":person("a")}
    ]})).await.expect("bind applicant");
    let reply = store
        .call(
            clerk(),
            "operation.frontier",
            json!({"operation":operation,"forms":["chain-root"],"as_of":AS_OF}),
        )
        .await
        .expect("recursive frontier");
    let items = reply["items"].as_array().unwrap();
    for (document_type, depth, edges) in [("chain-a", 0, 1), ("chain-b", 1, 1), ("chain-c", 2, 1)] {
        let item = items
            .iter()
            .find(|item| {
                item["kind"] == "document_missing" && item["document_type"] == document_type
            })
            .unwrap_or_else(|| panic!("missing {document_type}: {reply}"));
        assert_eq!(item["depth"], depth, "{reply}");
        assert_eq!(item["paths"].as_array().unwrap().len(), edges, "{reply}");
    }
    let edge_count = reply["graph"].as_array().unwrap().len();
    assert_eq!(edge_count, 3, "{reply}");
    assert_eq!(
        items
            .iter()
            .map(|item| item["paths"].as_array().unwrap().len())
            .sum::<usize>(),
        edge_count,
        "{reply}"
    );
}

async fn recursive_scope_store() -> Store {
    let store = Store::new().await;
    for (form, document_type, required, sha) in [
        ("scope-leaf", "scope-leaf", None, "1"),
        ("scope-a", "scope-target", Some("scope-leaf"), "2"),
        ("scope-b", "scope-target", Some("scope-leaf"), "3"),
        ("scope-root", "scope-root", Some("scope-target"), "4"),
    ] {
        let items = required.map(|required| vec![json!({"label":format!("Need {required}"), "page":1, "order":1,
            "item_kind":"attachment", "relation":"requires", "about":"applicant", "filled_by":"applicant", "document_type":required, "necessity":"required"})]).unwrap_or_default();
        let document = json!({"form_id":form, "revision":"1", "title":form,
            "source":{"url":format!("https://forms.example/{form}.pdf"), "sha256":sha.repeat(64)},
            "document_type":{"id":document_type,"name":document_type,"origin":"third_party"},
            "terms":{"kinds":["person"],"roles":["applicant"]},
            "subjects":[{"id":"applicant","kind":"person","role":"applicant"}],"items":items});
        store
            .call(clerk(), "forms.load", json!({"document":document}))
            .await
            .expect("load scope form");
    }
    store
        .define(
            clerk(),
            json!({"word_list":{"version":1,"words":[{"word":"returned","means":"sent_back"}]}}),
        )
        .await
        .expect("publish word list");
    store
}

/// Named and unnamed sent-back records keep their form roots and select recursive forms.
#[tokio::test]
async fn recursive_missing_type_respects_named_and_unnamed_record_scope() {
    for mode in [
        "none",
        "named-returned",
        "named-returned-explicit-b",
        "named-and-unnamed-returned",
        "present",
    ] {
        let store = recursive_scope_store().await;
        let operation = id(&store.open(json!({})).await.expect("open untyped"));
        store.call(clerk(), "operation.record", json!({"operation":operation,"items":[
            {"kind":"binding","key":"bind","slot":"applicant","role":"applicant","identity":person("a"),"observed_at":"2030-01-01T00:00:00Z"}
        ]})).await.expect("bind applicant");
        if mode != "none" {
            let mut items = vec![
                json!({"kind":"document","key":"named","document_type":"scope-target","form":"scope-a", "reference":"a","digest":format!("sha256:{}","5".repeat(64)),"observed_at":"2030-01-02T00:00:00Z"}),
            ];
            if mode == "named-and-unnamed-returned" {
                items.push(json!({"kind":"document","key":"unnamed","document_type":"scope-target","reference":"b","digest":format!("sha256:{}","6".repeat(64)),"observed_at":"2030-01-02T00:00:00Z"}));
            }
            store
                .call(
                    clerk(),
                    "operation.record",
                    json!({"operation":operation,"items":items}),
                )
                .await
                .expect("record documents");
            if mode != "present" {
                let keys = if mode == "named-and-unnamed-returned" {
                    vec!["named", "unnamed"]
                } else {
                    vec!["named"]
                };
                store.call(clerk(), "operation.record", json!({"operation":operation,"items":[
                    {"kind":"observation","key":"return","word":"returned","producer":"registry","about":keys,"observed_at":"2030-01-03T00:00:00Z"}
                ]})).await.expect("return documents");
            }
        }
        let requested = if mode == "named-returned-explicit-b" {
            vec!["scope-root", "scope-b"]
        } else {
            vec!["scope-root"]
        };
        let reply = store
            .call(
                clerk(),
                "operation.frontier",
                json!({"operation":operation,"forms":requested,"as_of":AS_OF}),
            )
            .await
            .expect("scope frontier");
        let items = reply["items"].as_array().unwrap();
        let root = items
            .iter()
            .find(|item| item["line"]["form"] == "scope-root");
        if mode == "present" {
            assert!(
                root.is_none(),
                "present document satisfies the unclassified requirement: {reply}"
            );
            assert_eq!(reply["lines_waiting"]["issuer_unresolved"], 0, "{reply}");
            continue;
        }
        let root = root.expect("root requires target");
        let edges = reply["graph"].as_array().unwrap();
        let targets: Vec<&str> = edges
            .iter()
            .filter(|edge| edge["source"] == root["id"])
            .filter_map(|edge| edge["provenance"]["item"]["form"].as_str())
            .collect();
        assert!(targets.contains(&"scope-a"), "{mode}: {reply}");
        assert_eq!(
            targets.contains(&"scope-b"),
            mode != "named-returned" && mode != "named-returned-explicit-b",
            "{mode}: {reply}"
        );
        if mode == "named-returned-explicit-b" {
            let b = items
                .iter()
                .find(|item| item["line"]["form"] == "scope-b")
                .expect("explicit form remains a root");
            assert_eq!(b["depth"], 0, "{reply}");
        }
    }
}

/// A type's historical form revision does not admit a current revision of another type.
#[tokio::test]
async fn recursive_frontier_ignores_form_moved_to_another_type() {
    let store = Store::new().await;
    for (form, revision, document_type, required, sha) in [
        ("moved-leaf", "1", "moved-leaf", None, "1"),
        ("moved-form", "1", "old-type", None, "2"),
        ("moved-form", "2", "new-type", Some("moved-leaf"), "3"),
        ("moved-root", "1", "moved-root", Some("old-type"), "4"),
    ] {
        let items = required.map(|required| vec![json!({"label":format!("Need {required}"), "page":1, "order":1,
            "item_kind":"attachment", "relation":"requires", "about":"applicant", "filled_by":"applicant", "document_type":required, "necessity":"required"})]).unwrap_or_default();
        store.call(clerk(), "forms.load", json!({"document":{
            "form_id":form,"revision":revision,"title":form,
            "source":{"url":format!("https://forms.example/{form}/{revision}.pdf"),"sha256":sha.repeat(64)},
            "document_type":{"id":document_type,"name":document_type,"origin":"third_party"},
            "terms":{"kinds":["person"],"roles":["applicant"]},
            "subjects":[{"id":"applicant","kind":"person","role":"applicant"}],"items":items
        }})).await.expect("load moved form");
    }
    let operation = id(&store.open(json!({})).await.expect("open untyped"));
    store.call(clerk(), "operation.record", json!({"operation":operation,"items":[{"kind":"binding","key":"bind","slot":"applicant","role":"applicant","identity":person("a")}]})).await.expect("bind");
    let reply = store
        .call(
            clerk(),
            "operation.frontier",
            json!({"operation":operation,"forms":["moved-root"],"as_of":AS_OF}),
        )
        .await
        .expect("frontier");
    let items = reply["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{reply}");
    assert_eq!(items[0]["line"]["form"], "moved-root", "{reply}");
    assert_eq!(reply["graph"].as_array().unwrap().len(), 1, "{reply}");
    assert!(
        reply["form_revisions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["form"] == "moved-form" && value["revision"] == "2"),
        "{reply}"
    );

    let other = id(&store.open(json!({})).await.expect("open another operation"));
    store.call(clerk(), "operation.record", json!({"operation":other,"items":[
        {"kind":"binding","key":"bind","slot":"applicant","role":"applicant","identity":person("a")},
        {"kind":"document","key":"doc","document_type":"old-type","reference":"doc","digest":format!("sha256:{}","5".repeat(64))}
    ]})).await.expect("record unnamed document");
    let roots = store
        .call(
            clerk(),
            "operation.frontier",
            json!({"operation":other,"as_of":AS_OF}),
        )
        .await
        .expect("unnamed root frontier");
    assert!(roots["items"].as_array().unwrap().is_empty(), "{roots}");
    assert!(
        roots["form_revisions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value["form"] == "moved-form" && value["revision"] == "2"),
        "{roots}"
    );
}

/// A later, longer route to an already-expanded form remains a second incoming edge.
#[tokio::test]
async fn recursive_frontier_retains_a_late_diamond_without_reexpanding() {
    let store = Store::new().await;
    let definitions: Vec<(&str, Vec<&str>, &str)> = vec![
        ("dia-z", vec![], "1"),
        ("dia-x", vec!["dia-z"], "2"),
        ("dia-y", vec!["dia-x"], "3"),
        ("dia-b", vec!["dia-y"], "4"),
        ("dia-a", vec!["dia-x"], "5"),
        ("dia-root", vec!["dia-a", "dia-b"], "6"),
    ];
    for (form, required, sha) in definitions {
        let items: Vec<Value> = required.iter().enumerate().map(|(index, required)| json!({
            "label":format!("Need {required}"), "page":1, "order":index+1,
            "item_kind":"attachment", "relation":"requires", "about":"applicant", "filled_by":"applicant", "document_type":required, "necessity":"required"
        })).collect();
        store.call(clerk(), "forms.load", json!({"document":{
            "form_id":form, "revision":"1", "title":form,
            "source":{"url":format!("https://forms.example/{form}.pdf"), "sha256":sha.repeat(64)},
            "document_type":{"id":form,"name":form,"origin":"third_party"},
            "terms":{"kinds":["person"],"roles":["applicant"]},
            "subjects":[{"id":"applicant","kind":"person","role":"applicant"}], "items":items
        }})).await.expect("load diamond form");
    }
    let operation = id(&store.open(json!({})).await.expect("open untyped"));
    store.call(clerk(), "operation.record", json!({"operation":operation,"items":[
        {"kind":"binding","key":"bind","slot":"applicant","role":"applicant","identity":person("a")}
    ]})).await.expect("bind applicant");
    let reply = store
        .call(
            clerk(),
            "operation.frontier",
            json!({"operation":operation,"forms":["dia-root"],"as_of":AS_OF}),
        )
        .await
        .expect("diamond frontier");
    let items = reply["items"].as_array().unwrap();
    let shared = items
        .iter()
        .find(|item| item["line"]["form"] == "dia-x" && item["document_type"] == "dia-z")
        .unwrap_or_else(|| panic!("missing shared item: {reply}"));
    assert_eq!(shared["depth"], 2, "{reply}");
    assert_eq!(shared["paths"].as_array().unwrap().len(), 2, "{reply}");
    let graph = reply["graph"].as_array().unwrap();
    assert_eq!(
        graph
            .iter()
            .filter(|edge| edge["target"] == shared["id"])
            .count(),
        2,
        "{reply}"
    );
    assert_eq!(
        items
            .iter()
            .map(|item| item["paths"].as_array().unwrap().len())
            .sum::<usize>(),
        graph.len(),
        "{reply}"
    );
}

/// A missing one-of remains one item while both alternative types are traversed.
#[tokio::test]
async fn recursive_one_of_traverses_each_member_without_requiring_both() {
    let store = Store::new().await;
    for (form, required, sha) in [
        ("alt-leaf-a", None, "1"),
        ("alt-leaf-b", None, "2"),
        ("alt-a", Some("alt-leaf-a"), "3"),
        ("alt-b", Some("alt-leaf-b"), "4"),
    ] {
        let items = required.map(|required| vec![json!({"label":format!("Need {required}"),"page":1,"order":1,"item_kind":"attachment","relation":"requires","about":"applicant","filled_by":"applicant","document_type":required,"necessity":"required"})]).unwrap_or_default();
        store.call(clerk(), "forms.load", json!({"document":{
            "form_id":form,"revision":"1","title":form,
            "source":{"url":format!("https://forms.example/{form}.pdf"),"sha256":sha.repeat(64)},
            "document_type":{"id":form,"name":form,"origin":"third_party"},
            "terms":{"kinds":["person"],"roles":["applicant"]},
            "subjects":[{"id":"applicant","kind":"person","role":"applicant"}],"items":items
        }})).await.expect("load alternative form");
    }
    store.call(clerk(), "forms.load", json!({"document":{
        "form_id":"alt-root","revision":"1","title":"Alternatives",
        "source":{"url":"https://forms.example/alternatives.pdf","sha256":"5".repeat(64)},
        "document_type":{"id":"alt-root","name":"Alternatives","origin":"applicant"},
        "terms":{"kinds":["person"],"roles":["applicant"]},
        "subjects":[{"id":"applicant","kind":"person","role":"applicant"}],
        "items":[
            {"label":"A","page":1,"order":1,"item_kind":"attachment","relation":"requires","about":"applicant","filled_by":"applicant","document_type":"alt-a","necessity":"one_of","group":"Proof of ID"},
            {"label":"B","page":1,"order":2,"item_kind":"attachment","relation":"requires","about":"applicant","filled_by":"applicant","document_type":"alt-b","necessity":"one_of","group":"PROOF---OF id"}
        ]
    }})).await.expect("load alternative root");
    let operation = id(&store.open(json!({})).await.expect("open untyped"));
    store.call(clerk(), "operation.record", json!({"operation":operation,"items":[{"kind":"binding","key":"bind","slot":"applicant","role":"applicant","identity":person("a")}]})).await.expect("bind");
    let reply = store
        .call(
            clerk(),
            "operation.frontier",
            json!({"operation":operation,"forms":["alt-root"],"as_of":AS_OF}),
        )
        .await
        .expect("alternative frontier");
    let items = reply["items"].as_array().unwrap();
    let root: Vec<&Value> = items
        .iter()
        .filter(|item| item["line"]["form"] == "alt-root")
        .collect();
    assert_eq!(root.len(), 1, "{reply}");
    assert_eq!(root[0]["line"]["group"], "Proof of ID", "{reply}");
    assert_eq!(
        root[0]["line"]["members"].as_array().unwrap().len(),
        2,
        "{reply}"
    );
    for child in ["alt-a", "alt-b"] {
        let item = items
            .iter()
            .find(|item| item["line"]["form"] == child)
            .unwrap_or_else(|| panic!("missing {child}: {reply}"));
        assert_eq!(item["depth"], 1, "{reply}");
        assert!(
            reply["graph"]
                .as_array()
                .unwrap()
                .iter()
                .any(|edge| edge["source"] == root[0]["id"]
                    && edge["target"] == item["id"]
                    && edge["provenance"]["via"]["requirement"]["alternative"] == true),
            "{reply}"
        );
    }

    store.call(clerk(), "operation.record", json!({"operation":operation,"items":[
        {"kind":"document","key":"present-a","document_type":"alt-a","reference":"a", "digest":format!("sha256:{}","6".repeat(64))}
    ]})).await.expect("record a group member");
    let present = store
        .call(
            clerk(),
            "operation.frontier",
            json!({"operation":operation,"forms":["alt-root"],"as_of":AS_OF}),
        )
        .await
        .expect("frontier with present alternative");
    let items = present["items"].as_array().unwrap();
    assert!(
        !items.iter().any(|item| item["line"]["form"] == "alt-root"),
        "{present}"
    );
    assert!(
        !items.iter().any(|item| item["line"]["form"] == "alt-b"),
        "{present}"
    );
    assert!(
        items.iter().any(|item| item["line"]["form"] == "alt-a"),
        "{present}"
    );
    assert_eq!(
        present["lines_waiting"]["issuer_unresolved"], 0,
        "{present}"
    );
    assert_eq!(present["issuer_unresolved"], json!([]), "{present}");
}

/// Current revisions can form a cycle; its closing edge is retained once.
#[tokio::test]
async fn recursive_frontier_keeps_a_cycle_edge_without_reexpanding() {
    let store = Store::new().await;
    for (form, revision, required, sha) in [
        ("cycle-a", "1", None, "1"),
        ("cycle-b", "1", Some("cycle-a"), "2"),
        ("cycle-a", "2", Some("cycle-b"), "3"),
    ] {
        let items = required.map(|required| vec![json!({"label":format!("Need {required}"),"page":1,"order":1,"item_kind":"attachment","relation":"requires","about":"applicant","filled_by":"applicant","document_type":required,"necessity":"required"})]).unwrap_or_default();
        store.call(clerk(), "forms.load", json!({"document":{
            "form_id":form,"revision":revision,"title":form,
            "source":{"url":format!("https://forms.example/{form}/{revision}.pdf"),"sha256":sha.repeat(64)},
            "document_type":{"id":form,"name":form,"origin":"third_party"},
            "terms":{"kinds":["person"],"roles":["applicant"]},
            "subjects":[{"id":"applicant","kind":"person","role":"applicant"}],"items":items
        }})).await.expect("load cycle form");
    }
    let operation = id(&store.open(json!({})).await.expect("open untyped"));
    store.call(clerk(), "operation.record", json!({"operation":operation,"items":[{"kind":"binding","key":"bind","slot":"applicant","role":"applicant","identity":person("a")}]})).await.expect("bind");
    let reply = store
        .call(
            clerk(),
            "operation.frontier",
            json!({"operation":operation,"forms":["cycle-a"],"as_of":AS_OF}),
        )
        .await
        .expect("cycle frontier");
    let items = reply["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{reply}");
    let a = items
        .iter()
        .find(|item| item["line"]["form"] == "cycle-a")
        .unwrap();
    let b = items
        .iter()
        .find(|item| item["line"]["form"] == "cycle-b")
        .unwrap();
    assert_eq!(a["depth"], 0, "{reply}");
    assert_eq!(b["depth"], 1, "{reply}");
    assert!(
        reply["graph"]
            .as_array()
            .unwrap()
            .iter()
            .any(|edge| edge["source"] == b["id"] && edge["target"] == a["id"]),
        "{reply}"
    );
    assert_eq!(
        items
            .iter()
            .map(|item| item["paths"].as_array().unwrap().len())
            .sum::<usize>(),
        reply["graph"].as_array().unwrap().len(),
        "{reply}"
    );
}
