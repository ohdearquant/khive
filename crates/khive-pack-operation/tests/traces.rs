//! `operation.trace` and `operation.traces` (ADR-222 A15.4, Amendment 20) against an in-memory
//! store holding the joint filing of the acceptance cases and an office's own forms.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "filing-types";
const OFFICE: &str = "local";
const D1: &str = "2030-01-01T00:00:00Z";
const D2: &str = "2030-01-02T00:00:00Z";

fn author() -> RequestIdentity {
    RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("type-author".to_owned()),
        ..Default::default()
    }
}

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

    async fn clerk(&self, verb: &str, params: Value) -> Result<Value, String> {
        self.call(clerk(), verb, params).await
    }

    async fn open(&self, params: Value) -> String {
        let opened = self.clerk("operation.open", params).await.expect("opened");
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
        .await
        .unwrap_or_else(|e| panic!("record {items}: {e}"));
    }

    async fn trace(&self, operation: &str) -> Result<Value, String> {
        self.clerk("operation.trace", json!({"operation": operation}))
            .await
    }

    async fn load(&self, form: Value) {
        self.clerk("forms.load", json!({"document": form}))
            .await
            .unwrap_or_else(|e| panic!("forms.load: {e}"));
    }
}

/// The office's site plan, whose line states the parcel number.
fn site_plan() -> Value {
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

/// The office's permit: the first revision asks the parcel number, the second asks a fee in its
/// place.
fn permit(revision: &str, field: &str) -> Value {
    json!({
        "form_id": "PR-1",
        "revision": revision,
        "title": "Permit",
        "source": {"url": "https://forms.example/PR-1.pdf", "sha256": "6".repeat(64)},
        "document_type": {"id": "permit", "name": "Permit", "origin": "applicant"},
        "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
        "terms": {"kinds": ["person"], "roles": ["applicant", "preparer"]},
        "fields": [
            {"name": "parcel number", "definition": "The number of the parcel.", "value_type": "text"},
            {"name": "permit fee", "definition": "The fee the permit costs.", "value_type": "amount"}
        ],
        "items": [{"label": "Field", "page": 1, "order": 1, "item_kind": "text",
            "about": "applicant", "filled_by": "applicant", "field": field}]
    })
}

fn document(key: &str, document_type: &str, issuer: &str) -> Value {
    json!({"kind": "document", "key": key, "document_type": document_type,
        "reference": format!("ref-{key}"), "digest": format!("sha256:{}", "3".repeat(64)),
        "issued_by": person(issuer), "observed_at": D1})
}

/// A site plan issued by the applicant, then a submission of the permit with the parcel number
/// recorded in the same change.
async fn permit_operation(store: &Store) -> String {
    let operation = store.open(json!({})).await;
    store
        .record(
            &operation,
            json!([
                {"kind": "binding", "key": "b1", "slot": "applicant", "identity": person("a1"),
                    "role": "applicant", "observed_at": D1},
                document("d1", "site-plan", "a1"),
            ]),
        )
        .await;
    store
        .record(
            &operation,
            json!([
                {"kind": "act", "key": "a1", "act_type": "submit", "by": "applicant",
                    "document_type": "permit", "observed_at": D2, "change": "c1"},
                {"kind": "fact", "key": "f1", "field": "parcel number", "value": "secret-17",
                    "observed_at": D2, "change": "c1"},
            ]),
        )
        .await;
    operation
}

fn names(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("names in {value}"))
        .iter()
        .map(|name| name.as_str().expect("name"))
        .collect()
}

#[tokio::test]
async fn a_type_whose_form_asks_a_field_an_earlier_type_states_comes_after_it() {
    let store = Store::new().await;
    store.load(site_plan()).await;
    store.load(permit("2030-01", "parcel number")).await;
    let operation = permit_operation(&store).await;

    let trace = store.trace(&operation).await.expect("trace");
    let elements = trace["elements"].as_array().expect("elements");
    assert_eq!(elements.len(), 2, "{trace}");
    let plan = &elements[0];
    assert_eq!(plan["act_type"], Value::Null, "{trace}");
    assert_eq!(plan["act_type_key"], Value::Null, "{trace}");
    assert_eq!(plan["document_type"], "site-plan");
    assert_eq!(plan["document_type_key"], "forms/document_type/site-plan");
    assert_eq!(plan["role"], "applicant");
    assert_eq!(plan["before"], json!([]));
    let submit = &elements[1];
    assert_eq!(submit["act_type"], "submit");
    assert_eq!(submit["act_type_key"], "operation/act_type/submit");
    assert_eq!(submit["document_type_key"], "forms/document_type/permit");
    assert_eq!(submit["role"], "applicant");
    assert_eq!(submit["before"], json!([0]), "{trace}");
    assert!(names(&submit["fields_before"]).is_empty(), "{trace}");
    assert_eq!(names(&submit["fields_after"]), ["parcel number"], "{trace}");
    assert!(!trace.to_string().contains("secret-17"), "{trace}");
    assert_eq!(trace["voided"], "keep");
    assert_eq!(trace["sent_back"], json!([]));
    let ordered = trace["key"].as_str().expect("key").to_owned();

    // The trace writes no node: a second read gives the same key.
    let again = store.trace(&operation).await.expect("trace again");
    assert_eq!(again["key"], ordered);

    // Control: the current revision of the permit no longer asks the parcel number, and the
    // pair is unordered.
    store.load(permit("2030-02", "permit fee")).await;
    let unordered = store
        .trace(&operation)
        .await
        .expect("trace after the revision");
    assert_eq!(unordered["elements"][1]["before"], json!([]), "{unordered}");
    assert_ne!(unordered["key"], ordered);
}

#[tokio::test]
async fn traces_groups_what_trace_reads_and_names_what_it_refuses() {
    let store = Store::new().await;
    store.load(site_plan()).await;
    store.load(permit("2030-01", "parcel number")).await;
    let first = permit_operation(&store).await;
    let second = permit_operation(&store).await;
    let ambiguous = store.open(json!({})).await;
    store
        .record(
            &ambiguous,
            json!([
                {"kind": "binding", "key": "b1", "slot": "applicant", "identity": person("a1"),
                    "role": "applicant", "observed_at": D1},
                {"kind": "binding", "key": "b2", "slot": "applicant", "identity": person("a2"),
                    "role": "preparer", "observed_at": D1},
                {"kind": "act", "key": "a1", "act_type": "submit", "by": "applicant",
                    "observed_at": D2},
            ]),
        )
        .await;
    let refused = store.trace(&ambiguous).await.expect_err("two roles");
    assert!(refused.contains("trace_role_ambiguous"), "{refused}");

    let traces = store
        .clerk("operation.traces", json!({"act_type": "submit"}))
        .await
        .expect("traces");
    assert_eq!(traces["matched"], 3, "{traces}");
    let groups = traces["groups"].as_array().expect("groups");
    assert_eq!(groups.len(), 1, "{traces}");
    assert_eq!(groups[0]["n"], 2);
    assert_eq!(groups[0]["of"], 3);
    assert_eq!(
        groups[0]["key"],
        store.trace(&first).await.expect("first")["key"]
    );
    assert_eq!(
        groups[0]["key"],
        store.trace(&second).await.expect("second")["key"]
    );
    let submit = &groups[0]["elements"][1];
    assert_eq!(submit["act_type"], "submit", "{traces}");
    assert_eq!(submit["fields_after"], json!({"parcel number": 2}));
    assert_eq!(submit["before"][0]["document_type"], "site-plan");
    assert_eq!(
        traces["refused"],
        json!([{"operation": ambiguous, "code": "trace_role_ambiguous"}])
    );
    assert!(
        !traces.to_string().contains("a1\""),
        "no identity: {traces}"
    );

    // A filter matching nothing matches nothing.
    let none = store
        .clerk("operation.traces", json!({"act_type": "stamp"}))
        .await
        .expect("traces");
    assert_eq!(none["matched"], 0);
    assert_eq!(none["groups"], json!([]));
    assert_eq!(none["refused"], json!([]));
}

#[tokio::test]
async fn a_typed_act_reads_its_step_type_and_an_imported_act_on_steps_of_two_acts_refuses() {
    let store = Store::new().await;
    let operation = store
        .open(json!({"type": "joint-filing", "bindings": {"preparer": person("p")}}))
        .await;
    store
        .record(
            &operation,
            json!([{"kind": "act", "key": "r1", "act_type": "request", "by": "preparer",
                "identity": person("p"), "observed_at": D1}]),
        )
        .await;
    let trace = store.trace(&operation).await.expect("trace");
    assert_eq!(
        trace["elements"],
        json!([{
            "act_type": "request", "document_type": null, "role": null,
            "act_type_key": "operation/act_type/request", "document_type_key": null,
            "sequence": trace["elements"][0]["sequence"],
            "observed_at": trace["elements"][0]["observed_at"],
            "before": [], "fields_before": [], "fields_after": [],
        }]),
        "{trace}"
    );

    // Imported with its steps changed: the digest of an act placed by act type does not cover
    // them, and import checks nothing against the pinned type.
    let exported = store
        .clerk("operation.export_records", json!({"ids": [operation]}))
        .await
        .expect("export");
    let mut document = exported.clone();
    let act = document["operations"][0]["records"]
        .as_array_mut()
        .expect("records")
        .iter_mut()
        .find(|record| record["kind"] == "act")
        .expect("the act");
    act["payload"]["steps"] = json!(["request", "sign"]);
    let mut unknown = exported.clone();
    let id = unknown["operations"][0]["operation_id"]
        .as_str()
        .expect("id")
        .to_owned();
    let last = if id.ends_with('0') { "1" } else { "0" };
    let other = format!("{}{last}", &id[..id.len() - 1]);
    unknown["operations"][0]["operation_id"] = json!(other);
    unknown["operations"][0]["records"]
        .as_array_mut()
        .expect("records")
        .iter_mut()
        .filter(|record| record["kind"] == "act")
        .for_each(|record| record["payload"]["steps"] = json!(["nowhere"]));

    let elsewhere = Store::new().await;
    for document in [&document, &unknown] {
        elsewhere
            .clerk("operation.import_records", json!({"document": document}))
            .await
            .unwrap_or_else(|e| panic!("import: {e}"));
    }
    let two_acts = elsewhere.trace(&id).await.expect_err("two act types");
    assert!(two_acts.contains("trace_act_type_ambiguous"), "{two_acts}");
    let no_step = elsewhere.trace(&other).await.expect_err("no such step");
    assert!(no_step.contains("trace_step_unknown"), "{no_step}");

    let traces = elsewhere
        .clerk("operation.traces", json!({"typed": true}))
        .await
        .expect("traces");
    assert_eq!(traces["matched"], 2, "{traces}");
    assert_eq!(traces["groups"], json!([]));
    let mut codes: Vec<(String, String)> = traces["refused"]
        .as_array()
        .expect("refused")
        .iter()
        .map(|row| {
            (
                row["operation"].as_str().expect("operation").to_owned(),
                row["code"].as_str().expect("code").to_owned(),
            )
        })
        .collect();
    let listed = codes.clone();
    codes.sort();
    assert_eq!(listed, codes, "refused rows are ordered by operation id");
    assert_eq!(codes, {
        let mut expected = vec![
            (id.clone(), "trace_act_type_ambiguous".to_owned()),
            (other.clone(), "trace_step_unknown".to_owned()),
        ];
        expected.sort();
        expected
    });
    let untyped = elsewhere
        .clerk("operation.traces", json!({"typed": false}))
        .await
        .expect("traces");
    assert_eq!(untyped["matched"], 0, "{untyped}");
}
