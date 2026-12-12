//! `operation.facts` (ADR-222 Amendment 43) against an in-memory store: for each field and
//! subject, the fact in force as the frontier reads it, with the record that states it.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const OFFICE: &str = "facts-office";
const D1: &str = "2001-01-01T00:00:00Z";
const D2: &str = "2001-01-02T00:00:00Z";
const D3: &str = "2001-01-03T00:00:00Z";

fn caller(actor: &str, namespace: &str) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.to_owned(),
        actor_id: Some(actor.to_owned()),
        owned_namespaces: vec![namespace.to_owned()],
        ..Default::default()
    }
}

fn clerk() -> RequestIdentity {
    caller("clerk-x", OFFICE)
}

/// An actor of another namespace that does not read the office's.
fn outsider() -> RequestIdentity {
    caller("outsider", "facts-elsewhere")
}

fn person(key: &str) -> Value {
    json!({"kind": "person", "key": key})
}

/// The time a reply gives for `at`.
fn shown(at: &str) -> String {
    at.replace("Z", ".000000Z")
}

fn fact(key: &str, field: &str, value: Value, at: &str) -> Value {
    json!({"kind": "fact", "key": key, "field": field, "value": value, "observed_at": at})
}

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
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
        let store = Self {
            registry,
            _runtime: runtime,
        };
        store
            .clerk(
                "forms.load",
                json!({"document": {
                    "form_id": "FACTS-TERMS", "revision": "r1", "title": "Facts vocabulary",
                    "source": {"url": "https://forms.example/facts.pdf",
                        "sha256": "4".repeat(64)},
                    "terms": {"kinds": ["person"], "roles": ["applicant"]},
                    "fields": [], "items": []}}),
            )
            .await;
        store
    }

    /// Dispatches `verb` as `identity`, naming its namespace on the call.
    async fn call(
        &self,
        identity: RequestIdentity,
        verb: &str,
        mut params: Value,
    ) -> Result<Value, String> {
        if let Value::Object(map) = &mut params {
            map.insert("namespace".to_owned(), json!(identity.namespace));
        }
        self.registry
            .dispatch_with_identity(verb, params, Some(identity))
            .await
            .map_err(|e| e.to_string())
    }

    async fn clerk(&self, verb: &str, params: Value) -> Value {
        let shown = params.to_string();
        self.call(clerk(), verb, params)
            .await
            .unwrap_or_else(|e| panic!("{verb} {shown}: {e}"))
    }

    /// An operation opened with no type.
    async fn open(&self) -> String {
        let opened = self
            .clerk("operation.open", json!({"observed_at": D1}))
            .await;
        opened["operation_id"]
            .as_str()
            .unwrap_or_else(|| panic!("operation id in {opened}"))
            .to_owned()
    }

    async fn record(&self, operation: &str, items: Value) {
        self.clerk(
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await;
    }

    async fn facts(&self, params: Value) -> Value {
        self.clerk("operation.facts", params).await
    }
}

#[tokio::test]
async fn the_last_fact_of_a_field_and_subject_is_in_force() {
    let store = Store::new().await;
    let operation = store.open().await;
    store
        .record(
            &operation,
            json!([
                {"kind": "binding", "key": "b1", "slot": "applicant", "identity": person("a1"),
                    "role": "applicant", "observed_at": D1},
                fact("f1", "permit fee", json!(120), D1),
            ]),
        )
        .await;
    let mut later = fact("f2", "permit fee", json!(150), D2);
    later["change"] = json!("c2");
    let mut about = fact("f3", "permit fee", json!(90), D2);
    about["change"] = json!("c2");
    about["identity"] = person("a1");
    store.record(&operation, json!([later, about])).await;

    let reply = store.facts(json!({"operation": operation})).await;
    assert_eq!(
        reply["facts"],
        json!([
            {"field": "permit fee", "identity": null, "value": 150, "sequence": 3, "key": "f2",
                "change": "c2", "observed_at": shown(D2), "recorded_by": "clerk-x",
                "superseded_by": null},
            {"field": "permit fee", "identity": person("a1"), "value": 90, "sequence": 4,
                "key": "f3", "change": "c2", "observed_at": shown(D2), "recorded_by": "clerk-x",
                "superseded_by": null},
        ]),
        "{reply}"
    );
    assert_eq!(reply["records_applied"], 4, "{reply}");
}

#[tokio::test]
async fn as_of_before_the_second_fact_gives_the_first() {
    let store = Store::new().await;
    let operation = store.open().await;
    store
        .record(
            &operation,
            json!([fact("f1", "permit fee", json!(120), D1)]),
        )
        .await;
    store
        .record(
            &operation,
            json!([fact("f2", "permit fee", json!(150), D3)]),
        )
        .await;

    let before = store
        .facts(json!({"operation": operation, "as_of": D2}))
        .await;
    assert_eq!(before["as_of"], json!(shown(D2)), "{before}");
    assert_eq!(before["records_applied"], 1, "{before}");
    let facts = before["facts"].as_array().expect("facts");
    assert_eq!(facts.len(), 1, "{before}");
    assert_eq!(facts[0]["value"], 120, "{before}");
    assert_eq!(facts[0]["sequence"], 1, "{before}");
    assert_eq!(facts[0]["change"], Value::Null, "{before}");

    let now = store.facts(json!({"operation": operation})).await;
    assert_eq!(now["facts"][0]["value"], 150, "{now}");
    assert_eq!(now["facts"][0]["sequence"], 2, "{now}");
}

#[tokio::test]
async fn basis_recorded_reads_a_back_dated_fact_in_stored_order() {
    let store = Store::new().await;
    let operation = store.open().await;
    store
        .record(
            &operation,
            json!([fact("f1", "permit fee", json!(120), D2)]),
        )
        .await;
    // Recorded after f1, observed before it.
    store
        .record(
            &operation,
            json!([fact("f2", "permit fee", json!(150), D1)]),
        )
        .await;

    let observed = store.facts(json!({"operation": operation})).await;
    assert_eq!(observed["basis"], "observed", "{observed}");
    assert_eq!(observed["facts"][0]["value"], 120, "{observed}");
    assert_eq!(observed["facts"][0]["sequence"], 1, "{observed}");

    let recorded = store
        .facts(json!({"operation": operation, "basis": "recorded"}))
        .await;
    assert_eq!(recorded["basis"], "recorded", "{recorded}");
    assert_eq!(recorded["facts"][0]["value"], 150, "{recorded}");
    assert_eq!(recorded["facts"][0]["sequence"], 2, "{recorded}");
    assert_eq!(
        recorded["facts"].as_array().map(Vec::len),
        Some(1),
        "{recorded}"
    );
}

#[tokio::test]
async fn an_operation_opened_with_no_type_gives_its_facts_alone_in_field_order() {
    let store = Store::new().await;
    let operation = store.open().await;
    store
        .record(
            &operation,
            json!([
                {"kind": "binding", "key": "b1", "slot": "applicant", "identity": person("a1"),
                    "role": "applicant", "observed_at": D1},
                fact("f1", "zoning district", json!("R-1"), D1),
                fact("f2", "parcel number", json!("17"), D1),
            ]),
        )
        .await;

    let reply = store.facts(json!({"operation": operation})).await;
    assert_eq!(reply["operation_id"], json!(operation), "{reply}");
    assert_eq!(reply["namespace"], OFFICE, "{reply}");
    assert_eq!(reply["type"], Value::Null, "{reply}");
    assert_eq!(reply["as_of"], Value::Null, "{reply}");
    assert_eq!(reply["basis"], "observed", "{reply}");
    assert_eq!(reply["records_applied"], 3, "{reply}");
    let fields: Vec<&str> = reply["facts"]
        .as_array()
        .expect("facts")
        .iter()
        .map(|fact| fact["field"].as_str().expect("field"))
        .collect();
    assert_eq!(fields, ["parcel number", "zoning district"], "{reply}");
}

#[tokio::test]
async fn an_operation_the_call_does_not_read_is_not_found() {
    let store = Store::new().await;
    let operation = store.open().await;
    store
        .record(
            &operation,
            json!([fact("f1", "permit fee", json!(120), D1)]),
        )
        .await;

    let refused = store
        .call(
            outsider(),
            "operation.facts",
            json!({"operation": operation}),
        )
        .await
        .expect_err("an operation of a namespace the call does not read");
    assert_eq!(refused, format!("not found: operation {operation}"));
}

#[tokio::test]
async fn a_superseded_record_gives_the_sequence_of_the_record_that_supersedes_it() {
    // The same operation imported twice under new ids, each with one more record copied from
    // its note fact: in one the copy supersedes the fee's record, in the control it supersedes
    // nothing.
    const SUPERSEDED: &str = "0190f000-0000-7000-8000-000000000011";
    const KEPT: &str = "0190f000-0000-7000-8000-000000000012";
    let store = Store::new().await;
    let operation = store.open().await;
    store
        .record(
            &operation,
            json!([
                fact("f1", "permit fee", json!(120), D1),
                fact("f2", "note", json!("x"), D1),
            ]),
        )
        .await;
    let exported = store
        .clerk("operation.export_records", json!({"ids": [operation]}))
        .await;
    let records = exported["operations"][0]["records"]
        .as_array()
        .unwrap_or_else(|| panic!("records in {exported}"))
        .clone();
    assert_eq!(records.len(), 2, "{exported}");
    let mut again = records[1].clone();
    again["sequence"] = json!(3);
    again["caller_key"] = json!("f2-again");
    for (id, supersedes) in [(KEPT, Value::Null), (SUPERSEDED, json!(1))] {
        let mut document = exported.clone();
        document["operations"][0]["operation_id"] = json!(id);
        let mut added = again.clone();
        added["supersedes_sequence"] = supersedes;
        document["operations"][0]["records"]
            .as_array_mut()
            .expect("records")
            .push(added);
        store
            .clerk("operation.import_records", json!({"document": document}))
            .await;
    }

    let superseded = store.facts(json!({"operation": SUPERSEDED})).await;
    let fee = &superseded["facts"][1];
    assert_eq!(fee["field"], "permit fee", "{superseded}");
    // The superseded record still states the fee in force, and names what supersedes it.
    assert_eq!(fee["sequence"], 1, "{superseded}");
    assert_eq!(fee["value"], 120, "{superseded}");
    assert_eq!(fee["superseded_by"], 3, "{superseded}");
    let note = &superseded["facts"][0];
    assert_eq!(note["field"], "note", "{superseded}");
    assert_eq!(note["sequence"], 3, "{superseded}");
    assert_eq!(note["superseded_by"], Value::Null, "{superseded}");

    let kept = store.facts(json!({"operation": KEPT})).await;
    assert_eq!(kept["facts"][1]["field"], "permit fee", "{kept}");
    assert_eq!(kept["facts"][1]["superseded_by"], Value::Null, "{kept}");
}
