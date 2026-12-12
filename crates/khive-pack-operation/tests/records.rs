//! operation.export_records and operation.import_records (ADR-222 A10.5): operations carried
//! out of one store and into another as one records document, the refusals that write nothing,
//! and the digest each record carries checked against the one operation.record computes.

use std::sync::{Arc, Mutex};

use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, PackRegistry,
    RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{SqlStatement, SqlValue};
use khive_types::Pack;
use serde_json::{json, Map, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "permit-types";
const OFFICE: &str = "local";
const D1: &str = "2030-01-01T09:00:00.000000Z";
const D2: &str = "2030-01-02T09:00:00.000000Z";
const D3: &str = "2030-01-03T09:00:00.000000Z";
const LATER: &str = "2100-01-01T00:00:00.000000Z";

/// The verb and actor of every request the gate is asked about, which are those of the audit
/// event the dispatch leaves.
#[derive(Debug, Default)]
struct Seen {
    requests: Mutex<Vec<(String, String)>>,
}

impl Gate for Seen {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        self.requests
            .lock()
            .expect("seen requests")
            .push((request.verb.clone(), request.actor.id.clone()));
        AllowAllGate.check(request)
    }
}

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
    seen: Arc<Seen>,
}

impl Store {
    fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("clerk".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let seen = Arc::new(Seen::default());
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("clerk".to_owned()));
        builder.with_gate(seen.clone());
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).expect("packs");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("schema");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            _runtime: runtime,
            seen,
        }
    }

    async fn as_actor(
        &self,
        namespace: &str,
        actor: &str,
        verb: &str,
        params: Value,
    ) -> Result<Value, RuntimeError> {
        let identity = RequestIdentity {
            namespace: namespace.to_owned(),
            actor_id: Some(actor.to_owned()),
            visible_namespaces: vec![TYPES.to_owned()],
            ..Default::default()
        };
        self.registry
            .dispatch_with_identity(verb, params, Some(identity))
            .await
    }

    async fn call(&self, verb: &str, params: Value) -> Value {
        self.as_actor(OFFICE, "clerk", verb, params.clone())
            .await
            .unwrap_or_else(|e| panic!("{verb} {params}: {e}"))
    }

    async fn refused(&self, verb: &str, params: Value) -> String {
        self.as_actor(OFFICE, "clerk", verb, params)
            .await
            .expect_err("refused")
            .to_string()
    }

    /// A permit whose office reviews it, stamps and seals it (two steps of one act type) and
    /// issues it once all three are done.
    async fn define(&self) {
        self.as_actor(
            TYPES,
            "author",
            "operation.define",
            json!({"namespace": TYPES, "document": {"operation_types": [{
                "id": "permit", "version": 1,
                "slots": [{"name": "office"}, {"name": "registry"}],
                "steps": [
                    {"name": "review", "by": "office", "act": "review"},
                    {"name": "stamp", "by": "office", "act": "stamp"},
                    {"name": "seal", "by": "office", "act": "stamp"},
                    {"name": "issue", "by": "office", "act": "issue",
                        "after": ["review", "stamp", "seal"], "outcome": true}
                ]
            }]}}),
        )
        .await
        .expect("define");
    }

    async fn open(&self, params: Value) -> String {
        self.call("operation.open", params).await["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    }

    async fn record(&self, operation: &str, items: Value) -> Value {
        self.call(
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await
    }

    /// Every operation of the office namespace, as a records document.
    async fn held(&self) -> Value {
        self.call("operation.export_records", json!({})).await
    }

    async fn import(&self, document: &Value) -> Result<Value, RuntimeError> {
        self.as_actor(
            OFFICE,
            "clerk",
            "operation.import_records",
            json!({"document": document}),
        )
        .await
    }

    async fn frontier(&self, operation: &str, as_of: &str) -> Value {
        self.call(
            "operation.frontier",
            json!({"operation": operation, "as_of": as_of}),
        )
        .await
    }
}

/// A parent permit and a child permit whose records hold every shape the digest covers
/// differently: bindings and a fact recorded with no stated time, an act by step and an act by
/// act type recorded at a stated time, and a fact carrying a change.
async fn office_store() -> (Store, String, String) {
    let store = Store::new();
    store.define().await;
    let bindings = json!({
        "office": {"kind": "party", "key": "clerk-1"},
        "registry": {"kind": "party", "key": "registrar-1"}
    });
    let parent = store
        .open(json!({"type": "permit", "bindings": bindings}))
        .await;
    let child = store
        .open(json!({"type": "permit", "bindings": bindings, "parent": parent}))
        .await;
    store
        .record(
            &child,
            json!([{"kind": "act", "key": "review-1", "step": "review", "observed_at": D1}]),
        )
        .await;
    store
        .record(
            &child,
            json!([{"kind": "fact", "key": "town", "field": "town", "value": "Hillside", "change": "change-1"}]),
        )
        .await;
    let stamped = store
        .record(
            &child,
            json!([{"kind": "act", "key": "stamp-1", "act_type": "stamp", "by": "office", "observed_at": D2}]),
        )
        .await;
    assert_eq!(
        stamped["recorded"][0]["steps"],
        json!(["stamp", "seal"]),
        "{stamped}"
    );
    (store, parent, child)
}

fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for key in keys {
                out.insert(key.clone(), sorted(&map[key]));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

/// The digest of a record's payload as submitted (an act given by act type without the steps
/// it was placed on) with the given observed time.
fn digest_of(payload: &Value, observed: Value) -> String {
    let mut submitted = payload.clone();
    if submitted.get("placed").is_some() {
        submitted.as_object_mut().expect("payload").remove("steps");
    }
    let envelope = json!({"payload": submitted, "observed_at_us": observed});
    let bytes = serde_json::to_string(&sorted(&envelope)).expect("envelope");
    format!("blake3:{}", blake3::hash(bytes.as_bytes()).to_hex())
}

/// Whether the record's item stated its observed time: its digest is the stated-time envelope.
/// A digest that is neither envelope fails the test.
fn stated(record: &Value) -> bool {
    let held = record["payload_digest"].as_str().expect("digest");
    if held == digest_of(&record["payload"], record["observed_at_us"].clone()) {
        return true;
    }
    assert_eq!(
        held,
        digest_of(&record["payload"], Value::Null),
        "neither envelope: {record}"
    );
    false
}

/// A record turned back into the item operation.record took: its kind and fields, its caller
/// key as key, an act given by act type with its act type and slot at the top and no steps, and
/// observed_at only when the item stated it.
fn to_item(record: &Value) -> Value {
    let mut item = record["payload"].as_object().expect("payload").clone();
    if let Some(Value::Object(placed)) = item.remove("placed") {
        item.remove("steps");
        item.extend(placed);
    }
    item.insert("key".to_owned(), record["caller_key"].clone());
    if stated(record) {
        let micros = record["observed_at_us"].as_i64().expect("observed");
        let time = chrono::DateTime::<chrono::Utc>::from_timestamp_micros(micros)
            .expect("time")
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
        item.insert("observed_at".to_owned(), json!(time));
    }
    Value::Object(item)
}

fn records_of<'a>(document: &'a Value, operation: &str) -> &'a Vec<Value> {
    document["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .find(|entry| entry["operation_id"] == operation)
        .and_then(|entry| entry["records"].as_array())
        .expect("the operation's records")
}

fn by_key<'a>(records: &'a [Value], key: &str) -> &'a Value {
    records
        .iter()
        .find(|record| record["caller_key"] == key)
        .unwrap_or_else(|| panic!("no record {key}"))
}

/// A frontier with what names the operation itself, and its parent, taken out.
fn frontier_body(mut frontier: Value) -> Value {
    let fields = frontier.as_object_mut().expect("frontier");
    for name in ["operation_id", "opened_at", "recorded_at", "parent"] {
        fields.remove(name);
    }
    frontier
}

/// Changes one character of the first text in a payload other than its kind.
fn change_one_byte(value: &mut Value, top: bool) -> bool {
    match value {
        Value::String(text) => {
            let last = text.pop().expect("non-empty text");
            text.push(if last == 'z' { 'y' } else { 'z' });
            true
        }
        Value::Object(fields) => fields
            .iter_mut()
            .filter(|(name, _)| !(top && name.as_str() == "kind"))
            .any(|(_, field)| change_one_byte(field, false)),
        Value::Array(items) => items.iter_mut().any(|item| change_one_byte(item, false)),
        _ => false,
    }
}

/// Section 4.9 row 15 without the bundle (12a): a second store that publishes the same type
/// imports the document, exports it again equal, and gives equal frontiers; a second import is
/// refused and writes nothing.
#[tokio::test]
async fn a_records_document_imports_into_a_second_store_and_exports_again_equal() {
    let (a, parent, child) = office_store().await;
    let document = a.held().await;
    assert_eq!(document["format"], "khive.operation.records.v1");
    let operations = document["operations"].as_array().expect("operations");
    assert_eq!(operations.len(), 2, "{document}");
    assert_eq!(operations[0]["operation_id"], parent.as_str());
    assert_eq!(operations[1]["parent_operation_id"], parent.as_str());
    assert_eq!(operations[1]["definition"]["id"], "permit");
    assert!(operations[1]["recorded_at_us"].is_i64(), "{document}");

    // The five shapes are present, and the digest tells a stated time from an unstated one.
    let records = records_of(&document, &child);
    let binding = by_key(records, "open:office:0");
    let review = by_key(records, "review-1");
    let town = by_key(records, "town");
    let stamp = by_key(records, "stamp-1");
    assert_eq!(review["payload"]["step"], "review");
    assert_eq!(stamp["payload"]["placed"]["act_type"], "stamp");
    assert_eq!(stamp["payload"]["steps"], json!(["stamp", "seal"]));
    assert_eq!(town["payload"]["change"], "change-1");
    assert_eq!(town["recorded_by"], "clerk");
    assert!(stated(review) && stated(stamp));
    assert!(!stated(binding) && !stated(town));

    let b = Store::new();
    b.define().await;
    let imported = b.import(&document).await.expect("import");
    assert_eq!(imported["operations"], json!([parent, child]));
    assert_eq!(imported["records"], 2 + 5);
    assert_eq!(b.held().await, document);
    for as_of in [D1, D2, D3, LATER] {
        assert_eq!(
            a.frontier(&child, as_of).await,
            b.frontier(&child, as_of).await,
            "{as_of}"
        );
    }

    let again = b.import(&document).await.expect_err("present").to_string();
    assert!(again.contains("operation_present"), "{again}");
    assert!(again.contains(&parent), "{again}");
    assert_eq!(b.held().await, document);
}

/// Every record of the document turned into an item is taken by operation.record as the same
/// item: a third store computes the digest the document carries, gives the same frontier on the
/// observed basis, and replays each item. A one-byte change to the payload of any record fails
/// the import with record_integrity, and the unchanged document then imports.
#[tokio::test]
async fn each_record_is_the_item_record_took_and_a_changed_byte_fails_the_import() {
    let (a, _parent, child) = office_store().await;
    let document = a.held().await;
    let records = records_of(&document, &child).clone();

    let c = Store::new();
    c.define().await;
    let replica = c.open(json!({"type": "permit"})).await;
    let items: Vec<Value> = records.iter().map(to_item).collect();
    for item in &items {
        let recorded = c.record(&replica, json!([item])).await;
        assert_eq!(recorded["recorded"][0]["replayed"], false, "{recorded}");
    }
    let copied = c.held().await;
    let copied = records_of(&copied, &replica);
    assert_eq!(copied.len(), records.len());
    for (original, copy) in records.iter().zip(copied) {
        assert_eq!(copy["caller_key"], original["caller_key"]);
        assert_eq!(copy["payload"], original["payload"], "{original}");
        assert_eq!(
            copy["payload_digest"], original["payload_digest"],
            "{original}"
        );
    }
    for item in &items {
        let replay = c.record(&replica, json!([item])).await;
        assert_eq!(replay["recorded"][0]["replayed"], true, "{replay}");
    }
    for as_of in [D1, D2, D3, LATER] {
        assert_eq!(
            frontier_body(a.frontier(&child, as_of).await),
            frontier_body(c.frontier(&replica, as_of).await),
            "{as_of}"
        );
    }

    let d = Store::new();
    d.define().await;
    let position = document["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .position(|entry| entry["operation_id"] == child.as_str())
        .expect("child");
    for index in 0..records.len() {
        let mut changed = document.clone();
        let payload = &mut changed["operations"][position]["records"][index]["payload"];
        assert!(change_one_byte(payload, true), "{payload}");
        let refused = d.import(&changed).await.expect_err("changed").to_string();
        assert!(refused.contains("record_integrity"), "{refused}");
        assert!(
            refused.contains(&format!("operation {child}, record {}", index + 1)),
            "{refused}"
        );
    }
    assert_eq!(d.held().await["operations"], json!([]));
    d.import(&document).await.expect("the unchanged document");
    assert_eq!(d.held().await, document);
}

/// A historical export with a colon in an identity kind cannot be imported under the new rule.
/// Removing the import guard must make this test fail: the document has a valid payload digest.
#[tokio::test]
async fn import_refuses_a_colon_in_an_identity_kind_before_writing() {
    let (source, parent, _) = office_store().await;
    let original = source.held().await;
    let mut document = original.clone();
    let operation = document["operations"]
        .as_array_mut()
        .expect("operations")
        .iter_mut()
        .find(|entry| entry["operation_id"] == parent)
        .expect("parent operation");
    let record = operation["records"]
        .as_array_mut()
        .expect("records")
        .iter_mut()
        .find(|record| record["caller_key"] == "open:office:0")
        .expect("office binding");
    let observed = if stated(record) {
        record["observed_at_us"].clone()
    } else {
        Value::Null
    };
    record["payload"]["identity"]["kind"] = json!("party:office");
    record["payload_digest"] = json!(digest_of(&record["payload"], observed));

    let destination = Store::new();
    destination.define().await;
    let refusal = destination
        .import(&document)
        .await
        .expect_err("invalid kind");
    let message = refusal.to_string();
    assert!(
        message.contains("identity kind must not contain ':'"),
        "{message}"
    );
    assert!(message.contains("record"), "{message}");
    assert_eq!(destination.held().await["operations"], json!([]));
    destination.import(&original).await.expect("valid control");
    assert_eq!(destination.held().await, original);
}

/// An imported observation whose producing identity has a colon in its kind is refused naming
/// `payload.by`, and nothing is written. The same document with a plain kind imports.
#[tokio::test]
async fn import_refuses_a_colon_in_an_observation_by_kind_before_writing() {
    let document_with = |by_kind: &str| {
        let mut payload = json!({"kind": "observation", "word": "returned", "producer": "office", "by": {"kind": by_kind, "key": "clerk-1"}});
        payload["change"] = json!("change-1");
        let record = json!({"sequence": 1, "kind": "observation", "caller_key": "observed-1", "payload_digest": digest_of(&payload, json!(1)), "payload": payload, "observed_at_us": 1, "recorded_at_us": 1, "supersedes_sequence": null, "recorded_by": null});
        json!({"format": "khive.operation.records.v1", "operations": [{"operation_id": "observation-by-kind", "definition": null, "parent_operation_id": null, "opened_by": "original-clerk", "opened_at_us": 0, "recorded_at_us": null, "records": [record]}]})
    };

    let store = Store::new();
    let message = store
        .import(&document_with("party:office"))
        .await
        .expect_err("invalid by kind")
        .to_string();
    assert!(message.contains("payload.by"), "{message}");
    assert!(
        message.contains("identity kind must not contain ':'"),
        "{message}"
    );
    assert!(
        !message.contains("record_integrity"),
        "valid digest must not be the reason: {message}"
    );
    assert_eq!(store.held().await["operations"], json!([]));

    let control = document_with("party");
    store.import(&control).await.expect("plain kind imports");
    assert_eq!(store.held().await, control);
}

/// Each refusal names its code and writes nothing.
#[tokio::test]
async fn an_import_refused_writes_nothing() {
    let (a, parent, child) = office_store().await;
    let document = a.held().await;
    let position = |id: &str| {
        document["operations"]
            .as_array()
            .expect("operations")
            .iter()
            .position(|entry| entry["operation_id"] == id)
            .expect("operation")
    };
    let (p, c) = (position(&parent), position(&child));

    let undefined = Store::new();
    let refused = undefined.import(&document).await.expect_err("missing");
    assert!(
        refused.to_string().contains("definition_missing"),
        "{refused}"
    );
    assert_eq!(undefined.held().await["operations"], json!([]));

    let store = Store::new();
    store.define().await;
    let mut cases: Vec<(&str, Value)> = Vec::new();
    let mut mismatch = document.clone();
    mismatch["operations"][c]["definition"]["digest"] = json!(format!("blake3:{}", "0".repeat(64)));
    cases.push(("definition_mismatch", mismatch));
    let orphan = json!({"format": document["format"], "operations": [document["operations"][c]]});
    cases.push(("unknown_parent", orphan));
    let mut gap = document.clone();
    gap["operations"][c]["records"]
        .as_array_mut()
        .expect("records")
        .remove(1);
    cases.push(("record_integrity", gap));
    let mut later = document.clone();
    later["operations"][c]["records"][2]["supersedes_sequence"] = json!(3);
    cases.push(("record_integrity", later));
    let mut repeated_key = document.clone();
    let first_key = repeated_key["operations"][p]["records"][0]["caller_key"].clone();
    repeated_key["operations"][p]["records"][1]["caller_key"] = first_key;
    cases.push(("record_integrity", repeated_key));
    let mut kind = document.clone();
    kind["operations"][c]["records"][2]["kind"] = json!("fact");
    cases.push(("record_integrity", kind));
    let mut decisions = document.clone();
    decisions["decisions"] = json!([]);
    cases.push(("invalid_document", decisions));
    let mut operation_key = document.clone();
    operation_key["operations"][p]["sources"] = json!([]);
    cases.push(("invalid_document", operation_key));
    let mut record_key = document.clone();
    record_key["operations"][c]["records"][0]["approved_by"] = json!("x");
    cases.push(("invalid_document", record_key));
    let mut format = document.clone();
    format["format"] = json!("khive.operation.records.v2");
    cases.push(("invalid_document", format));
    let twice = json!({"format": document["format"], "operations": [document["operations"][p], document["operations"][p]]});
    cases.push(("invalid_document", twice));
    let too_many: Vec<Value> = (0..10_001).map(|_| json!({})).collect();
    let mut large = document.clone();
    large["operations"][p]["records"] = json!(too_many);
    cases.push(("import_too_large", large));
    let crowded = json!({"format": document["format"], "operations": too_many});
    cases.push(("import_too_large", crowded));
    // town was recorded with no stated time, so it was observed when it was recorded.
    let town = records_of(&document, &child)
        .iter()
        .position(|record| record["caller_key"] == "town")
        .expect("town");
    let mut backdated = document.clone();
    let observed = &mut backdated["operations"][c]["records"][town]["observed_at_us"];
    *observed = json!(observed.as_i64().expect("observed") - 1);
    cases.push(("record_integrity", backdated));

    for (code, case) in cases {
        let refused = store.import(&case).await.expect_err(code).to_string();
        assert!(refused.contains(code), "{code}: {refused}");
        assert_eq!(store.held().await["operations"], json!([]), "{code}");
    }
    store
        .import(&document)
        .await
        .expect("the unchanged document");
    assert_eq!(store.held().await, document);
}

/// The payload is counted as records are read, before each record's digest: a document that
/// crosses the payload bound is refused as too large, not by the digest of the record that
/// crosses it.
#[tokio::test]
async fn the_payload_bound_is_counted_before_each_digest() {
    let (a, _parent, child) = office_store().await;
    let document = a.held().await;
    let c = document["operations"]
        .as_array()
        .expect("operations")
        .iter()
        .position(|entry| entry["operation_id"] == child.as_str())
        .expect("child");
    let town = records_of(&document, &child)
        .iter()
        .position(|record| record["caller_key"] == "town")
        .expect("town");
    let mut large = document.clone();
    let value = &mut large["operations"][c]["records"][town]["payload"]["value"];
    assert_eq!(*value, json!("Hillside"));
    *value = json!("x".repeat(5 * 1024 * 1024));

    let b = Store::new();
    b.define().await;
    let refused = b.import(&large).await.expect_err("large").to_string();
    assert!(refused.contains("import_too_large"), "{refused}");
    assert!(!refused.contains("record_integrity"), "{refused}");
    assert_eq!(b.held().await["operations"], json!([]));
}

/// Both selection queries stop at the overflow witness, before loading every matching row.
#[tokio::test]
async fn an_export_of_more_operations_than_the_bound_is_refused() {
    let source = Store::new();
    source.define().await;
    source.open(json!({"type": "permit"})).await;
    let template = source.held().await["operations"][0].clone();
    let operation = |index: usize| {
        let mut entry = template.clone();
        entry["operation_id"] = json!(format!("bounded-{index:05}"));
        entry["opened_at_us"] = json!(index / 2); // pin the id tie-break, too
        entry
    };
    let store = Store::new();
    store.define().await;
    let entries: Vec<Value> = (0..10_000).rev().map(operation).collect();
    store
        .import(&json!({"format": "khive.operation.records.v1", "operations": entries}))
        .await
        .expect("exact operation bound imports");
    for selector in [json!({}), json!({"type": "permit"})] {
        let exported = store.call("operation.export_records", selector).await;
        let rows = exported["operations"].as_array().unwrap();
        assert_eq!(rows.len(), 10_000);
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row, &operation(index), "open time, then id order");
        }
    }
    store.import(&json!({"format": "khive.operation.records.v1", "operations": [operation(10_000), operation(10_001)]}))
        .await.expect("two further operations are valid imports");
    for selector in [json!({}), json!({"type": "permit"})] {
        let refused = store.refused("operation.export_records", selector).await;
        assert!(refused.contains("export_too_large"), "{refused}");
        assert!(refused.contains("at least 10001 operations"), "{refused}");
        assert!(
            !refused.contains("10002"),
            "the query must stop at bound plus one: {refused}"
        );
    }
    let last = store
        .call(
            "operation.export_records",
            json!({"ids": ["bounded-10001"]}),
        )
        .await;
    assert_eq!(
        last["operations"],
        json!([operation(10_001)]),
        "the unvisited row really exists"
    );
}

/// A token for the type namespace reaches no operation through either verb; the office's token
/// exports the operations and the office of a second store imports them. The import's audit event names the
/// importing actor, and the rows keep the document's actors.
#[tokio::test]
async fn a_type_namespace_token_reaches_no_operation_and_an_import_is_the_importers() {
    let (a, parent, child) = office_store().await;
    let document = a
        .call("operation.export_records", json!({"ids": [child, parent]}))
        .await;
    assert_eq!(document, a.held().await, "ids are ordered by open time");

    // A call that names the type namespace writes there; export_records then reads that
    // namespace alone.
    let types = |verb: &'static str, mut params: Value| {
        params["namespace"] = json!(TYPES);
        let a = &a;
        async move { a.as_actor(TYPES, "author", verb, params).await }
    };
    for params in [json!({}), json!({"type": "permit"})] {
        let refused = types("operation.export_records", params)
            .await
            .expect_err("type token");
        assert!(
            refused.to_string().contains("instance_in_type_namespace"),
            "{refused}"
        );
    }
    let refused = types("operation.export_records", json!({"ids": [child]}))
        .await
        .expect_err("not readable");
    assert!(matches!(refused, RuntimeError::NotFound(_)), "{refused}");
    assert_eq!(refused.to_string().matches(OFFICE).count(), 0, "{refused}");

    let b = Store::new();
    b.define().await;
    let refused = b
        .as_actor(
            TYPES,
            "author",
            "operation.import_records",
            json!({"document": document, "namespace": TYPES}),
        )
        .await
        .expect_err("type namespace");
    assert_eq!(b.held().await["operations"], json!([]));
    assert!(
        refused.to_string().contains("instance_in_type_namespace"),
        "{refused}"
    );
    b.seen.requests.lock().expect("seen").clear();
    let imported = b
        .as_actor(
            OFFICE,
            "importer",
            "operation.import_records",
            json!({"document": document}),
        )
        .await
        .expect("a second office imports");
    assert_eq!(imported["operations"], json!([parent, child]));
    let seen = b.seen.requests.lock().expect("seen").clone();
    assert_eq!(
        seen,
        vec![("operation.import_records".to_owned(), "importer".to_owned())]
    );
    let exported = b.held().await;
    assert_eq!(exported, document);
    assert_eq!(exported["operations"][1]["opened_by"], "clerk");
    assert_eq!(records_of(&exported, &child)[0]["recorded_by"], "clerk");
}

/// An operation opened with no type exports with a null definition and imports into a store
/// that publishes nothing.
#[tokio::test]
async fn an_untyped_operation_travels_with_no_definition() {
    let a = Store::new();
    let untyped = a.open(json!({})).await;
    a.record(
        &untyped,
        json!([{"kind": "fact", "key": "note", "field": "note", "value": {"text": "filed"}, "observed_at": D1}]),
    )
    .await;
    let document = a.held().await;
    assert_eq!(document["operations"][0]["definition"], Value::Null);
    let b = Store::new();
    b.import(&document).await.expect("import");
    assert_eq!(b.held().await, document);
}

/// A document item, keyed `key`, giving `digest`.
fn document_item(key: &str, digest: String) -> Value {
    json!([{"kind": "document", "key": key, "document_type": "permit",
        "reference": "file:permit", "digest": digest, "observed_at": D1}])
}

/// Loads the office's permit form, whose document type a document record of an operation with no
/// type names.
async fn load_permit(store: &Store) {
    store
        .call(
            "forms.load",
            json!({"document": {
                "form_id": "PR-1",
                "revision": "2030-01",
                "title": "Permit",
                "source": {"url": "https://forms.example/PR-1.pdf", "sha256": "6".repeat(64)},
                "document_type": {"id": "permit", "name": "Permit", "origin": "applicant"},
                "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
                "terms": {"kinds": ["person"], "roles": ["applicant"]},
                "fields": [{"name": "parcel number", "definition": "The number of the parcel.",
                    "value_type": "text"}],
                "items": [{"label": "Field", "page": 1, "order": 1, "item_kind": "text",
                    "about": "applicant", "filled_by": "applicant", "field": "parcel number"}]
            }}),
        )
        .await;
}

/// A document record's digest is `<algorithm>:<hex>` (ADR-222 A8.2). `operation.record` refuses
/// any other shape as `digest_shape`, naming the algorithms it takes, and writes nothing; each
/// algorithm at its full output is taken.
#[tokio::test]
async fn record_takes_a_document_digest_only_as_an_algorithm_and_its_full_hex() {
    let store = Store::new();
    load_permit(&store).await;
    let untyped = store.open(json!({})).await;
    for digest in [
        format!("sha256:{}", "A".repeat(64)),
        format!("sha256:{}", "a".repeat(63)),
        format!("sha512:{}", "a".repeat(64)),
        format!("md5:{}", "a".repeat(32)),
        format!("SHA256:{}", "a".repeat(64)),
        format!("sha256:{}", "g".repeat(64)),
        "a".repeat(64),
    ] {
        let refused = store
            .refused(
                "operation.record",
                json!({"operation": untyped, "items": document_item("copy", digest.clone())}),
            )
            .await;
        assert!(
            refused.contains("digest_shape")
                && refused.contains("sha256, sha384, sha512, blake3")
                && refused.contains(&digest),
            "{digest}: {refused}"
        );
    }
    assert_eq!(
        store.held().await["operations"][0]["records"],
        json!([]),
        "a refused digest writes nothing"
    );
    for (algorithm, digits) in [
        ("sha256", 64),
        ("sha384", 96),
        ("sha512", 128),
        ("blake3", 64),
    ] {
        let digest = format!("{algorithm}:{}", "0".repeat(digits));
        store
            .record(&untyped, document_item(algorithm, digest.clone()))
            .await;
    }
    assert_eq!(
        store.held().await["operations"][0]["records"]
            .as_array()
            .map(Vec::len),
        Some(4)
    );
}

/// A document record held before the digest check keeps its value: import takes it as written,
/// and it exports and imports again unchanged.
#[tokio::test]
async fn a_held_bare_document_digest_survives_export_and_import() {
    let a = Store::new();
    load_permit(&a).await;
    let untyped = a.open(json!({})).await;
    a.record(
        &untyped,
        document_item("copy", format!("sha256:{}", "1".repeat(64))),
    )
    .await;
    let mut held = a.held().await;
    // The bare value a store written before the check holds.
    let record = &mut held["operations"][0]["records"][0];
    record["payload"]["digest"] = json!("1".repeat(64));
    record["payload_digest"] = json!(digest_of(
        &record["payload"],
        record["observed_at_us"].clone()
    ));
    let b = Store::new();
    load_permit(&b).await;
    b.import(&held).await.expect("a held bare digest imports");
    let exported = b.held().await;
    assert_eq!(exported, held);
    let c = Store::new();
    load_permit(&c).await;
    c.import(&exported).await.expect("and imports again");
    assert_eq!(c.held().await, held);
}

/// An operation with no type is neither opened nor imported in a namespace that publishes
/// operation definitions; the office, which publishes none, opens it and imports it.
#[tokio::test]
async fn an_untyped_operation_is_not_written_where_types_are_published() {
    let a = Store::new();
    a.define().await;
    let refused = a
        .as_actor(
            TYPES,
            "author",
            "operation.open",
            json!({"namespace": TYPES}),
        )
        .await
        .expect_err("an untyped open in the type namespace");
    assert!(
        refused.to_string().contains("instance_in_type_namespace"),
        "{refused}"
    );
    let untyped = a.open(json!({})).await;
    a.record(
        &untyped,
        json!([{"kind": "fact", "key": "note", "field": "note", "value": "filed", "observed_at": D1}]),
    )
    .await;
    let document = a.held().await;
    assert_eq!(document["operations"][0]["definition"], Value::Null);

    let b = Store::new();
    b.define().await;
    let refused = b
        .as_actor(
            TYPES,
            "author",
            "operation.import_records",
            json!({"document": document, "namespace": TYPES}),
        )
        .await
        .expect_err("an untyped import into the type namespace");
    assert!(
        refused.to_string().contains("instance_in_type_namespace")
            && refused.to_string().contains(&untyped),
        "{refused}"
    );
    // The refused import wrote nothing: an operation it had written would be refused here as
    // operation_present, since an operation id is held once per store.
    let imported = b.import(&document).await.expect("the office imports it");
    assert_eq!(imported["operations"], json!([untyped]));
    assert_eq!(b.held().await, document);
}

/// A namespace that publishes a type of its own opens and imports no operation, a typed one
/// pinning another namespace's type included; the same open and import pass in a store where
/// that namespace publishes nothing.
#[tokio::test]
async fn a_typed_operation_is_not_written_where_any_type_is_published() {
    let (a, parent, child) = office_store().await;
    let document = a
        .call("operation.export_records", json!({"ids": [parent, child]}))
        .await;

    let b = Store::new();
    b.define().await;
    b.call(
        "operation.define",
        json!({"document": {"operation_types": [{
            "id": "receipt", "version": 1,
            "slots": [{"name": "office"}],
            "steps": [{"name": "file", "by": "office", "act": "file", "outcome": true}]
        }]}}),
    )
    .await;
    let refused = b.refused("operation.open", json!({"type": "permit"})).await;
    assert!(
        refused.contains("instance_in_type_namespace")
            && refused.contains("permit")
            && refused.contains(TYPES),
        "{refused}"
    );
    let refused = b
        .import(&document)
        .await
        .expect_err("a typed import into a namespace that publishes a type")
        .to_string();
    assert!(
        refused.contains("instance_in_type_namespace")
            && refused.contains(&parent)
            && refused.contains(TYPES),
        "{refused}"
    );
    let held = b
        .call("operation.export_records", json!({"type": "permit"}))
        .await;
    assert_eq!(held["operations"], json!([]), "nothing was written");

    // The controls: where the office publishes nothing, the same open and import pass.
    let c = Store::new();
    c.define().await;
    c.open(json!({"type": "permit"})).await;
    let d = Store::new();
    d.define().await;
    let imported = d.import(&document).await.expect("the office imports it");
    assert_eq!(imported["operations"], json!([parent, child]));
}

/// export_records takes ids or type, not both; an unknown id is not found; more ids than the
/// operation bound are refused before any is read; a document over the payload bound is refused
/// naming its counts, which stop at the operation that crosses it, and a smaller one passes.
#[tokio::test]
async fn an_export_is_bounded_and_names_its_operations_one_way() {
    let (a, parent, child) = office_store().await;
    let both = a
        .refused(
            "operation.export_records",
            json!({"ids": [parent], "type": "permit"}),
        )
        .await;
    assert!(both.contains("not given together"), "{both}");
    let unknown = a
        .as_actor(
            OFFICE,
            "clerk",
            "operation.export_records",
            json!({"ids": ["no-such"]}),
        )
        .await
        .expect_err("unknown");
    assert!(matches!(unknown, RuntimeError::NotFound(_)), "{unknown}");
    let many: Vec<String> = (0..10_001)
        .map(|index| format!("no-such-{index}"))
        .collect();
    let crowded = a
        .refused("operation.export_records", json!({"ids": many}))
        .await;
    assert!(crowded.contains("export_too_large"), "{crowded}");
    assert!(crowded.contains("10001 operations"), "{crowded}");
    let by_type = a
        .call("operation.export_records", json!({"type": "permit"}))
        .await;
    assert_eq!(by_type, a.held().await);

    let text = "x".repeat(8000);
    let facts: Vec<Value> = (0..560)
        .map(|index| json!({"kind": "fact", "key": format!("page-{index}"), "field": "page", "value": text}))
        .collect();
    a.record(&child, json!(facts)).await;
    // Opened after child, so it is counted after the operation that crosses the bound.
    let later = a.open(json!({})).await;
    a.record(
        &later,
        json!([{"kind": "fact", "key": "note", "field": "note", "value": "filed"}]),
    )
    .await;
    let refused = a.refused("operation.export_records", json!({})).await;
    assert!(refused.contains("export_too_large"), "{refused}");
    assert!(refused.contains("at least 567 records"), "{refused}");
    let small = a
        .call("operation.export_records", json!({"ids": [parent]}))
        .await;
    assert_eq!(small["operations"].as_array().expect("operations").len(), 1);
}

#[tokio::test]
async fn import_collisions_respect_read_scope_without_replacing_global_ids() {
    let source = Store::new();
    let id = source.open(json!({})).await;
    source.record(&id, json!([{"kind": "fact", "key": "private-note", "field": "note", "value": "Foreign-only value"}])).await;
    let document = source.held().await;
    let store = Store::new();
    store
        .as_actor(
            "private-office",
            "owner",
            "operation.import_records",
            json!({"namespace": "private-office", "document": document}),
        )
        .await
        .expect("first import into another namespace");
    // Identity supplies gate context; only the explicit parameter routes this write.
    // Check storage directly so a default-local fixture cannot impersonate a hidden row.
    {
        let mut reader = store._runtime.sql().reader().await.expect("sql reader");
        let row = reader
            .query_row(SqlStatement::new(
                "SELECT namespace FROM operations WHERE operation_id = ?1",
                vec![SqlValue::Text(id.clone())],
            ))
            .await
            .expect("stored namespace query")
            .expect("imported operation");
        assert_eq!(row.text("namespace").expect("namespace"), "private-office");
    }
    let foreign_before = store
        .as_actor(
            "private-office",
            "owner",
            "operation.export_records",
            json!({"namespace": "private-office"}),
        )
        .await
        .unwrap();
    let mut new_entry = document["operations"][0].clone();
    new_entry["operation_id"] = json!("new-before-hidden-collision");
    let incoming =
        json!({"format": document["format"], "operations": [new_entry, document["operations"][0]]});
    let imported = store
        .import(&incoming)
        .await
        .expect_err("hidden global collision");
    let exported = store
        .as_actor(
            OFFICE,
            "clerk",
            "operation.export_records",
            json!({"ids": [id]}),
        )
        .await
        .expect_err("outside read scope");
    assert!(
        matches!(&imported, RuntimeError::NotFound(message) if message == &format!("operation {id}")),
        "{imported}"
    );
    assert_eq!(imported.to_string(), exported.to_string());
    for forbidden in ["private-office", "Foreign-only value", "operation_present"] {
        assert!(!imported.to_string().contains(forbidden));
    }
    assert_eq!(
        store.held().await["operations"],
        json!([]),
        "the earlier new operation must not commit"
    );
    let visible = store
        .registry
        .dispatch_with_identity(
            "operation.import_records",
            json!({"document": incoming}),
            Some(RequestIdentity {
                namespace: OFFICE.into(),
                actor_id: Some("clerk".into()),
                visible_namespaces: vec![TYPES.into(), "private-office".into()],
                ..Default::default()
            }),
        )
        .await
        .expect_err("visible existing id");
    assert!(
        visible.to_string().contains("operation_present"),
        "{visible}"
    );
    assert_eq!(store.held().await["operations"], json!([]));
    assert_eq!(
        store
            .as_actor(
                "private-office",
                "owner",
                "operation.export_records",
                json!({"namespace": "private-office"})
            )
            .await
            .unwrap(),
        foreign_before
    );

    // New ids must remain importable; refusal parity does not make successful imports
    // indistinguishable from occupied global ids.
    let fresh = json!({"format": document["format"], "operations": [new_entry]});
    store.import(&fresh).await.expect("new global id");
    assert_eq!(store.held().await, fresh);
    let same = store
        .import(&fresh)
        .await
        .expect_err("already in this namespace");
    assert!(same.to_string().contains("operation_present"), "{same}");
}

#[tokio::test]
async fn imported_payload_keys_are_closed_but_known_legacy_shapes_and_values_are_exact() {
    // Import validates stored shapes, not today's record admission against a pinned type.
    // Optional nulls/empty lists and the separately encoded change member remain exact.
    let payloads = [
        json!({"kind": "binding", "slot": "applicant", "identity": {"kind": "party", "key": "a", "label": null, "entity_id": null}, "role": null, "qualifier": null}),
        json!({"kind": "fact", "field": "note", "value": {"future_field": {"word": "opaque"}}, "identity": null}),
        json!({"kind": "act", "step": "review", "steps": [], "identity": null, "placed": null, "document": null, "document_type": null}),
        json!({"kind": "act", "placed": {"act_type": "stamp", "by": "office", "role": null}, "steps": ["stamp", "seal"]}),
        json!({"kind": "variant", "variant": "paper"}),
        json!({"kind": "observation", "word": "returned", "producer": "office", "identity": null, "check": null, "text": "review again", "about": ["act-key"]}),
        json!({"kind": "document", "document_type": "permit", "reference": "file:permit", "digest": "held-digest", "issued_by": null, "issued_on": null, "form": "PERMIT", "revision": "r1"}),
        json!({"kind": "goal", "goal": "issue permit"}),
    ];
    let records: Vec<Value> = payloads.into_iter().enumerate().map(|(index, mut payload)| {
        payload["change"] = json!("change-1");
        json!({"sequence": index + 1, "kind": payload["kind"], "caller_key": format!("record-{index}"), "payload_digest": digest_of(&payload, json!(1)), "payload": payload, "observed_at_us": 1, "recorded_at_us": 1, "supersedes_sequence": null, "recorded_by": null})
    }).collect();
    let document = json!({"format": "khive.operation.records.v1", "operations": [{"operation_id": "known-payload-shapes", "definition": null, "parent_operation_id": null, "opened_by": "original-clerk", "opened_at_us": 0, "recorded_at_us": null, "records": records}]});
    let store = Store::new();
    for index in 0..records.len() {
        let mut extra = document.clone();
        let record = &mut extra["operations"][0]["records"][index];
        record["payload"]["future_field"] = json!("not a field of this record kind");
        record["payload_digest"] = json!(digest_of(&record["payload"], json!(1)));
        let refused = store
            .import(&extra)
            .await
            .expect_err("unknown payload member")
            .to_string();
        assert!(refused.contains("invalid_document"), "{refused}");
        assert!(refused.contains("future_field"), "{refused}");
        assert!(
            !refused.contains("record_integrity"),
            "valid digest must not be the reason: {refused}"
        );
        assert_eq!(store.held().await["operations"], json!([]));
    }
    let mut wrong_kind = document.clone();
    let record = &mut wrong_kind["operations"][0]["records"][1];
    record["payload"]["word"] = json!("belongs only to observations");
    record["payload_digest"] = json!(digest_of(&record["payload"], json!(1)));
    let refused = store
        .import(&wrong_kind)
        .await
        .expect_err("per-kind keys")
        .to_string();
    assert!(
        refused.contains("invalid_document") && refused.contains("word"),
        "{refused}"
    );
    store.import(&document).await.expect("known stored shapes");
    assert_eq!(
        store.held().await,
        document,
        "known payload bytes, digests, nulls and opaque values survive"
    );
}
