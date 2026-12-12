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
const D3: &str = "2030-01-03T00:00:00Z";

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
    permit_operation_opened(store, json!({})).await
}

/// The same, on an operation opened with `opened`.
async fn permit_operation_opened(store: &Store, opened: Value) -> String {
    let operation = store.open(opened).await;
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
async fn trace_reads_the_element_bound_and_refuses_one_more() {
    const LIMIT: usize = 1024;
    let store = Store::new().await;
    store.load(site_plan()).await;
    let operation = store.open(json!({})).await;

    for start in [0, 1000] {
        let end = (start + 1000).min(LIMIT);
        let items: Vec<Value> = (start..end)
            .map(|index| {
                json!({"kind": "act", "key": format!("a{index}"), "act_type": "submit",
                    "role": "applicant", "observed_at": D1})
            })
            .collect();
        store.record(&operation, json!(items)).await;
    }
    let trace = store.trace(&operation).await.expect("at the bound");
    assert_eq!(trace["elements"].as_array().expect("elements").len(), LIMIT);

    store
        .record(
            &operation,
            json!([{"kind": "act", "key": "extra", "act_type": "submit",
                "role": "applicant", "observed_at": D1}]),
        )
        .await;
    let refused = store.trace(&operation).await.expect_err("above the bound");
    assert!(refused.contains("trace_too_many_elements"), "{refused}");
    assert!(
        refused.contains("1025") && refused.contains("1024"),
        "{refused}"
    );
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
    assert_eq!(plan["directly_before"], json!([]));
    let submit = &elements[1];
    assert_eq!(submit["act_type"], "submit");
    assert_eq!(submit["act_type_key"], "operation/act_type/submit");
    assert_eq!(submit["document_type_key"], "forms/document_type/permit");
    assert_eq!(submit["role"], "applicant");
    assert_eq!(submit["directly_before"], json!([0]), "{trace}");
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
    assert_eq!(
        unordered["elements"][1]["directly_before"],
        json!([]),
        "{unordered}"
    );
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
            "directly_before": [], "on_document_before": [], "fields_before": [],
            "fields_after": [],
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
    // Imported with its steps removed: an act on a typed operation placed on no step, which
    // `record` never writes.
    let mut unplaced = exported.clone();
    let third_last = if id.ends_with('2') { "3" } else { "2" };
    let third = format!("{}{third_last}", &id[..id.len() - 1]);
    unplaced["operations"][0]["operation_id"] = json!(third);
    unplaced["operations"][0]["records"]
        .as_array_mut()
        .expect("records")
        .iter_mut()
        .filter(|record| record["kind"] == "act")
        .for_each(|record| {
            let payload = record["payload"].as_object_mut().expect("payload");
            payload.remove("steps");
            payload.remove("step");
        });

    let elsewhere = Store::new().await;
    for document in [&document, &unknown, &unplaced] {
        elsewhere
            .clerk("operation.import_records", json!({"document": document}))
            .await
            .unwrap_or_else(|e| panic!("import: {e}"));
    }
    let two_acts = elsewhere.trace(&id).await.expect_err("two act types");
    assert!(two_acts.contains("trace_act_type_ambiguous"), "{two_acts}");
    let no_step = elsewhere.trace(&other).await.expect_err("no such step");
    assert!(no_step.contains("trace_step_unknown"), "{no_step}");
    let unplaced_read = elsewhere
        .trace(&third)
        .await
        .expect_err("placed on no step");
    assert!(
        unplaced_read.contains("trace_step_unknown") && unplaced_read.contains("placed on no step"),
        "{unplaced_read}"
    );

    let traces = elsewhere
        .clerk("operation.traces", json!({"typed": true}))
        .await
        .expect("traces");
    assert_eq!(traces["matched"], 3, "{traces}");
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
            (third.clone(), "trace_step_unknown".to_owned()),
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

/// A form of a document type of its own whose first line asks `asks` and whose second states
/// `states`; `digit` keeps the source digests apart.
fn asking_and_stating(
    form: &str,
    document_type: &str,
    asks: &str,
    states: &str,
    digit: char,
) -> Value {
    let mut fields =
        vec![json!({"name": asks, "definition": format!("The {asks}."), "value_type": "text"})];
    if states != asks {
        fields.push(
            json!({"name": states, "definition": format!("The {states}."), "value_type": "text"}),
        );
    }
    json!({
        "form_id": form,
        "revision": "2030-01",
        "title": form,
        "source": {"url": format!("https://forms.example/{form}.pdf"), "sha256": digit.to_string().repeat(64)},
        "document_type": {"id": document_type, "name": document_type, "origin": "applicant"},
        "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
        "terms": {"kinds": ["person"], "roles": ["applicant", "preparer"]},
        "fields": fields,
        "items": [
            {"label": "Asked", "page": 1, "order": 1, "item_kind": "text",
                "about": "applicant", "filled_by": "applicant", "field": asks},
            {"label": "Stated", "page": 1, "order": 2, "item_kind": "text",
                "relation": "states", "about": "applicant", "field": states}
        ]
    })
}

/// The trace of a new operation holding one document of each type given, at the time given.
async fn documents_trace(store: &Store, documents: &[(&str, &str)]) -> Value {
    let operation = store.open(json!({})).await;
    let items: Vec<Value> = documents
        .iter()
        .enumerate()
        .map(|(n, (document_type, at))| {
            json!({"kind": "document", "key": format!("d{n}"), "document_type": document_type,
                "reference": format!("ref-{n}"), "digest": format!("sha256:{}", "3".repeat(64)),
                "observed_at": at})
        })
        .collect();
    store.record(&operation, Value::Array(items)).await;
    store.trace(&operation).await.expect("trace")
}

fn directly_before(trace: &Value) -> Vec<Value> {
    trace["elements"]
        .as_array()
        .unwrap_or_else(|| panic!("elements in {trace}"))
        .iter()
        .map(|element| element["directly_before"].clone())
        .collect()
}

#[tokio::test]
async fn two_types_that_need_each_other_are_ordered_through_the_forms_walk() {
    let store = Store::new().await;
    store
        .load(asking_and_stating("T1-1", "t-one", "alpha", "beta", '7'))
        .await;
    store
        .load(asking_and_stating("T2-1", "t-two", "beta", "alpha", '8'))
        .await;
    // With no t-one element between them, two t-two elements are unordered.
    let apart = documents_trace(&store, &[("t-two", D1), ("t-two", D3)]).await;
    assert_eq!(directly_before(&apart), [json!([]), json!([])], "{apart}");
    // A t-one element observed between them orders all three.
    let between = documents_trace(&store, &[("t-two", D1), ("t-one", D2), ("t-two", D3)]).await;
    assert_eq!(
        directly_before(&between),
        [json!([]), json!([0]), json!([1])],
        "{between}"
    );
    // The observed times order two types that each need the other, and an equal time leaves
    // them unordered.
    let ordered = documents_trace(&store, &[("t-one", D1), ("t-two", D2)]).await;
    assert_eq!(
        directly_before(&ordered),
        [json!([]), json!([0])],
        "{ordered}"
    );
    let equal = documents_trace(&store, &[("t-one", D1), ("t-two", D1)]).await;
    assert_eq!(directly_before(&equal), [json!([]), json!([])], "{equal}");
}

#[tokio::test]
async fn two_documents_of_one_type_that_asks_and_states_one_field_are_unordered() {
    let store = Store::new().await;
    store
        .load(asking_and_stating(
            "CL-1",
            "claim",
            "claim number",
            "claim number",
            '9',
        ))
        .await;
    let trace = documents_trace(&store, &[("claim", D1), ("claim", D2)]).await;
    assert_eq!(directly_before(&trace), [json!([]), json!([])], "{trace}");
}

#[tokio::test]
async fn an_attachment_requiring_line_orders_its_type_after_the_type_it_takes() {
    let store = Store::new().await;
    store.load(site_plan()).await;
    // The permit asks a fee no document states, and takes a site plan as an attachment.
    let mut permit_taking_plan = permit("2030-01", "permit fee");
    permit_taking_plan["items"]
        .as_array_mut()
        .expect("items")
        .push(
            json!({"label": "Site plan", "page": 1, "order": 2, "item_kind": "attachment",
            "relation": "requires", "filled_by": "applicant", "document_type": "site-plan"}),
        );
    store.load(permit_taking_plan).await;
    let operation = permit_operation(&store).await;
    let ordered = store.trace(&operation).await.expect("trace");
    assert_eq!(
        directly_before(&ordered),
        [json!([]), json!([0])],
        "{ordered}"
    );

    // Control: the current revision takes no attachment, and the pair is unordered.
    store.load(permit("2030-02", "permit fee")).await;
    let unordered = store.trace(&operation).await.expect("trace");
    assert_eq!(
        directly_before(&unordered),
        [json!([]), json!([])],
        "{unordered}"
    );
}

#[tokio::test]
async fn a_later_call_reusing_a_change_key_at_another_time_starts_its_own_group() {
    let store = Store::new().await;
    store.load(site_plan()).await;
    store.load(permit("2030-01", "parcel number")).await;
    let operation = permit_operation(&store).await;
    // A later call, at another recorded time, reuses the act's change key for a fact.
    std::thread::sleep(std::time::Duration::from_millis(5));
    store
        .record(
            &operation,
            json!([{"kind": "fact", "key": "f2", "field": "permit fee", "value": "secret-18",
                "observed_at": D2, "change": "c1"}]),
        )
        .await;
    let trace = store.trace(&operation).await.expect("trace");
    let submit = &trace["elements"][1];
    assert_eq!(submit["act_type"], "submit", "{trace}");
    assert_eq!(names(&submit["fields_after"]), ["parcel number"], "{trace}");
}

async fn concepts(store: &Store, identity: RequestIdentity) -> Value {
    let listed = store
        .call(identity, "list", json!({"kind": "concept", "limit": 200}))
        .await
        .expect("list");
    assert_eq!(listed["has_more"], false, "{listed}");
    let rows = ["items", "entities"]
        .iter()
        .filter_map(|key| listed[*key].as_array())
        .map(Vec::len)
        .sum::<usize>();
    assert!(rows > 0, "the working graph holds nodes: {listed}");
    listed
}

#[tokio::test]
async fn trace_and_traces_leave_the_working_graph_as_it_was() {
    let store = Store::new().await;
    store.load(site_plan()).await;
    store.load(permit("2030-01", "parcel number")).await;
    let operation = permit_operation(&store).await;
    let before = (
        concepts(&store, clerk()).await,
        concepts(&store, author()).await,
    );
    store.trace(&operation).await.expect("trace");
    store
        .clerk(
            "operation.trace",
            json!({"operation": operation, "voided": "drop"}),
        )
        .await
        .expect("trace under drop");
    for voided in ["keep", "drop"] {
        store
            .clerk("operation.traces", json!({"voided": voided}))
            .await
            .expect("traces");
    }
    let after = (
        concepts(&store, clerk()).await,
        concepts(&store, author()).await,
    );
    assert_eq!(before, after);
}

fn counts(reply: &Value) -> (Value, Vec<u64>) {
    let groups = reply["groups"]
        .as_array()
        .unwrap_or_else(|| panic!("groups in {reply}"));
    (
        reply["matched"].clone(),
        groups
            .iter()
            .map(|group| group["n"].as_u64().expect("n"))
            .collect(),
    )
}

#[tokio::test]
async fn keep_and_drop_count_one_population_and_goal_and_typed_select_in_the_read() {
    let store = Store::new().await;
    store.load(site_plan()).await;
    store.load(permit("2030-01", "parcel number")).await;
    store
        .clerk(
            "operation.define",
            json!({"document": {"goal_list": {"version": 1, "goals": [{"term": "zoning permit"}]}}}),
        )
        .await
        .expect("goal list");
    store
        .clerk(
            "operation.define",
            json!({"document": {"word_list": {"version": 1,
                "words": [{"word": "returned", "means": "sent_back"}]}}}),
        )
        .await
        .expect("word list");
    let goal = json!({"goals": ["zoning permit"]});
    for _ in 0..2 {
        permit_operation_opened(&store, goal.clone()).await;
    }
    // The third operation for the goal had its submission sent back.
    let returned = permit_operation_opened(&store, goal.clone()).await;
    store
        .record(
            &returned,
            json!([{"kind": "observation", "key": "o1", "word": "returned",
                "producer": "registry", "about": ["a1"], "observed_at": D2}]),
        )
        .await;
    // One operation for no goal, and one of a published type.
    permit_operation(&store).await;
    let typed = store
        .open(json!({"type": "joint-filing", "bindings": {"preparer": person("p")}}))
        .await;
    store
        .record(
            &typed,
            json!([{"kind": "act", "key": "r1", "act_type": "request", "by": "preparer",
                "identity": person("p"), "observed_at": D1}]),
        )
        .await;
    let traces = |params: Value| store.clerk("operation.traces", params);

    // One population, both modes: keep groups the three operations for the goal as one, drop
    // reads the one sent back without its submission.
    let kept = traces(json!({"goal": "zoning permit"}))
        .await
        .expect("keep");
    let dropped = traces(json!({"goal": "zoning permit", "voided": "drop"}))
        .await
        .expect("drop");
    assert_eq!(counts(&kept), (json!(3), vec![3]), "{kept}");
    assert_eq!(counts(&dropped), (json!(3), vec![2, 1]), "{dropped}");
    assert_eq!(kept["groups"][0]["sent_back"], 1, "{kept}");
    assert_eq!(dropped["groups"][0]["left_out"], 0, "{dropped}");
    assert_eq!(dropped["groups"][1]["left_out"], 1, "{dropped}");

    // An operation whose only submission was sent back is matched under keep, not under drop.
    let submit = json!({"goal": "zoning permit", "act_type": "submit"});
    let mut submit_dropped = submit.clone();
    submit_dropped["voided"] = json!("drop");
    let kept = traces(submit).await.expect("keep");
    let dropped = traces(submit_dropped).await.expect("drop");
    assert_eq!(counts(&kept), (json!(3), vec![3]), "{kept}");
    assert_eq!(counts(&dropped), (json!(2), vec![2]), "{dropped}");

    // goal and typed select the operations read.
    for (params, matched) in [
        (json!({}), 5),
        (json!({"typed": false}), 4),
        (json!({"typed": true}), 1),
        (json!({"goal": "zoning permit", "typed": true}), 0),
        (json!({"goal": "renewal"}), 0),
    ] {
        let reply = traces(params.clone()).await.expect("traces");
        assert_eq!(reply["matched"], matched, "{params}: {reply}");
    }
}
