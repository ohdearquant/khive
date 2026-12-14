//! Acts on one document (ADR-222 A44.5) against an in-memory store: `operation.trace`'s
//! `on_document_before`, `operation.traces`' `on_document_order`, and the `after` a version 1
//! proposed from a group reads from it.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const GOAL: &str = "application";
const D1: &str = "2030-01-01T00:00:00Z";
const D2: &str = "2030-01-02T00:00:00Z";
const D3: &str = "2030-01-03T00:00:00Z";
const D4: &str = "2030-01-04T00:00:00Z";
const D5: &str = "2030-01-05T00:00:00Z";

fn clerk() -> RequestIdentity {
    RequestIdentity {
        namespace: "local".to_owned(),
        actor_id: Some("clerk-x".to_owned()),
        ..Default::default()
    }
}

fn person(key: &str) -> Value {
    json!({"kind": "person", "key": key})
}

/// The application form: one line that states the applicant's name, so the form graph puts no
/// order between two acts on an application.
fn application_form() -> Value {
    json!({
        "form_id": "AP-1",
        "revision": "2030-01",
        "title": "Application",
        "source": {"url": "https://forms.example/AP-1.pdf", "sha256": "7".repeat(64)},
        "document_type": {"id": "application", "name": "Application", "origin": "applicant"},
        "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
        "terms": {"kinds": ["person"], "roles": ["applicant"]},
        "fields": [{"name": "applicant name", "definition": "The applicant's name.", "value_type": "text"}],
        "items": [{"label": "Name", "page": 1, "order": 1, "item_kind": "text",
            "relation": "states", "about": "applicant", "field": "applicant name"}]
    })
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
            .call("forms.load", json!({"document": application_form()}))
            .await;
        store
            .call(
                "operation.define",
                json!({"document": {"goal_list": {"version": 1, "goals": [{"term": GOAL}]}}}),
            )
            .await;
        store
            .call(
                "operation.define",
                json!({"document": {"word_list": {"version": 1, "words": [
                    {"word": "granted", "means": "reached"}]}}}),
            )
            .await;
        store
    }

    async fn dispatch(&self, verb: &str, params: Value) -> Result<Value, String> {
        self.registry
            .dispatch_with_identity(verb, params, Some(clerk()))
            .await
            .map_err(|e| e.to_string())
    }

    async fn call(&self, verb: &str, params: Value) -> Value {
        let shown = params.to_string();
        self.dispatch(verb, params)
            .await
            .unwrap_or_else(|e| panic!("{verb} {shown}: {e}"))
    }

    /// An operation of the goal: the applicant bound, the application documents `documents`,
    /// then each act `(act_type, document, observed_at)` naming the document it is on, then the
    /// application granted. Each item is recorded by a call of its own, in the order given.
    async fn filing(&self, documents: &[&str], acts: &[(&str, &str, &str)]) -> String {
        let opened = self
            .call(
                "operation.open",
                json!({"goals": [GOAL], "observed_at": D1}),
            )
            .await;
        let operation = opened["operation_id"]
            .as_str()
            .unwrap_or_else(|| panic!("operation id in {opened}"))
            .to_owned();
        let mut items = vec![json!({"kind": "binding", "key": "b1", "slot": "applicant",
            "identity": person("a1"), "role": "applicant", "observed_at": D1})];
        for document in documents {
            items.push(json!({"kind": "document", "key": document, "document_type": "application",
                "reference": format!("ref-{document}"), "digest": format!("sha256:{}", "3".repeat(64)),
                "issued_by": person("a1"), "observed_at": D1}));
        }
        for (index, (act_type, document, at)) in acts.iter().enumerate() {
            items.push(
                json!({"kind": "act", "key": format!("act-{index}"), "act_type": act_type,
                "by": "applicant", "document": document, "observed_at": at}),
            );
        }
        items.push(
            json!({"kind": "observation", "key": "o1", "word": "granted",
            "producer": "registry", "observed_at": D5}),
        );
        for item in items {
            self.call(
                "operation.record",
                json!({"operation": operation, "items": [item]}),
            )
            .await;
        }
        operation
    }

    /// prepare, sign and submit on one application, observed in that order.
    async fn in_order(&self) -> String {
        self.filing(
            &["app"],
            &[
                ("prepare", "app", D2),
                ("sign", "app", D3),
                ("submit", "app", D4),
            ],
        )
        .await
    }

    async fn trace(&self, operation: &str) -> Value {
        self.call("operation.trace", json!({"operation": operation}))
            .await
    }

    /// The one group of the goal.
    async fn group(&self) -> Value {
        let traces = self.call("operation.traces", json!({"goal": GOAL})).await;
        let groups = traces["groups"].as_array().expect("groups");
        assert_eq!(groups.len(), 1, "one group: {traces}");
        groups[0].clone()
    }
}

/// The (earlier, later) act types of a group's `on_document_order`, each checked for n of N.
fn pairs(group: &Value) -> Vec<(String, String)> {
    let n = &group["n"];
    let of = &group["of"];
    group["on_document_order"]
        .as_array()
        .unwrap_or_else(|| panic!("on_document_order in {group}"))
        .iter()
        .map(|pair| {
            assert_eq!(&pair["n"], n, "{pair}");
            assert_eq!(&pair["of"], of, "{pair}");
            assert_eq!(pair["later"]["document_type"], "application", "{pair}");
            let act = |side: &str| {
                pair[side]["act_type"]
                    .as_str()
                    .unwrap_or_else(|| panic!("{side} in {pair}"))
                    .to_owned()
            };
            (act("earlier"), act("later"))
        })
        .collect()
}

fn pair(earlier: &str, later: &str) -> (String, String) {
    (earlier.to_owned(), later.to_owned())
}

/// The act types of the elements `on_document_before` names for the element of `act_type`.
fn on_document_before(trace: &Value, act_type: &str) -> Vec<String> {
    let elements = trace["elements"].as_array().expect("elements");
    let element = elements
        .iter()
        .find(|element| element["act_type"] == act_type)
        .unwrap_or_else(|| panic!("{act_type} in {trace}"));
    let mut acts: Vec<String> = element["on_document_before"]
        .as_array()
        .unwrap_or_else(|| panic!("on_document_before in {element}"))
        .iter()
        .map(|position| {
            let position = position.as_u64().expect("position") as usize;
            elements[position]["act_type"]
                .as_str()
                .expect("act type")
                .to_owned()
        })
        .collect();
    acts.sort();
    acts
}

#[tokio::test]
async fn trace_gives_the_acts_on_the_same_document_observed_earlier() {
    let store = Store::new().await;
    let operation = store.in_order().await;
    let trace = store.trace(&operation).await;
    assert!(on_document_before(&trace, "prepare").is_empty(), "{trace}");
    assert_eq!(on_document_before(&trace, "sign"), ["prepare"], "{trace}");
    assert_eq!(
        on_document_before(&trace, "submit"),
        ["prepare", "sign"],
        "{trace}"
    );
    // The form graph orders none of them, so the trace order is unchanged and empty.
    for element in trace["elements"].as_array().expect("elements") {
        assert_eq!(element["directly_before"], json!([]), "{trace}");
    }

    // The same acts naming only the document type are on no document, and the trace key is
    // the same: the key does not read the document.
    let opened = store
        .call(
            "operation.open",
            json!({"goals": [GOAL], "observed_at": D1}),
        )
        .await;
    let typed_only = opened["operation_id"].as_str().expect("id").to_owned();
    let mut items = vec![json!({"kind": "binding", "key": "b1", "slot": "applicant",
        "identity": person("a1"), "role": "applicant", "observed_at": D1})];
    for (index, (act_type, at)) in [("prepare", D2), ("sign", D3), ("submit", D4)]
        .into_iter()
        .enumerate()
    {
        items.push(
            json!({"kind": "act", "key": format!("act-{index}"), "act_type": act_type,
            "by": "applicant", "document_type": "application", "observed_at": at}),
        );
    }
    store
        .call(
            "operation.record",
            json!({"operation": typed_only, "items": items}),
        )
        .await;
    let unordered = store.trace(&typed_only).await;
    assert_eq!(unordered["key"], trace["key"], "{unordered}");
    for element in unordered["elements"].as_array().expect("elements") {
        assert_eq!(element["on_document_before"], json!([]), "{unordered}");
    }
}

#[tokio::test]
async fn traces_gives_the_pairs_every_operation_orders() {
    let store = Store::new().await;
    for _ in 0..3 {
        store.in_order().await;
    }
    let group = store.group().await;
    assert_eq!(group["n"], 3, "{group}");
    assert_eq!(
        pairs(&group),
        [
            pair("prepare", "sign"),
            pair("prepare", "submit"),
            pair("sign", "submit"),
        ],
        "{group}"
    );
}

#[tokio::test]
async fn one_operation_observing_two_acts_the_other_way_removes_their_pair() {
    let store = Store::new().await;
    store.in_order().await;
    store.in_order().await;
    store
        .filing(
            &["app"],
            &[
                ("sign", "app", D2),
                ("prepare", "app", D3),
                ("submit", "app", D4),
            ],
        )
        .await;
    let group = store.group().await;
    assert_eq!(
        group["n"], 3,
        "the order of acts does not change the key: {group}"
    );
    assert_eq!(
        pairs(&group),
        [pair("prepare", "submit"), pair("sign", "submit")],
        "{group}"
    );
}

#[tokio::test]
async fn one_operation_observing_two_acts_at_one_time_removes_their_pair() {
    let store = Store::new().await;
    store.in_order().await;
    store.in_order().await;
    store
        .filing(
            &["app"],
            &[
                ("prepare", "app", D3),
                ("sign", "app", D3),
                ("submit", "app", D4),
            ],
        )
        .await;
    let group = store.group().await;
    assert_eq!(
        pairs(&group),
        [pair("prepare", "submit"), pair("sign", "submit")],
        "{group}"
    );
}

#[tokio::test]
async fn one_operation_putting_two_acts_on_two_documents_removes_their_pairs() {
    let store = Store::new().await;
    store.in_order().await;
    store.in_order().await;
    store
        .filing(
            &["app", "copy"],
            &[
                ("prepare", "app", D2),
                ("sign", "copy", D3),
                ("submit", "app", D4),
            ],
        )
        .await;
    let group = store.group().await;
    assert_eq!(group["n"], 3, "{group}");
    assert_eq!(pairs(&group), [pair("prepare", "submit")], "{group}");
}

#[tokio::test]
async fn a_group_of_one_operation_gives_no_pair() {
    let store = Store::new().await;
    store.in_order().await;
    let group = store.group().await;
    assert_eq!(group["n"], 1, "{group}");
    assert_eq!(group["on_document_order"], json!([]), "{group}");
}

#[tokio::test]
async fn a_back_dated_act_is_ordered_by_its_observed_time() {
    let store = Store::new().await;
    // submit is recorded first; prepare is recorded after it with an earlier observed time.
    let operation = store
        .filing(&["app"], &[("submit", "app", D4), ("prepare", "app", D2)])
        .await;
    let trace = store.trace(&operation).await;
    assert_eq!(trace["reordered"], true, "{trace}");
    assert_eq!(on_document_before(&trace, "submit"), ["prepare"], "{trace}");
    assert!(on_document_before(&trace, "prepare").is_empty(), "{trace}");
}

#[tokio::test]
async fn a_version_one_proposed_from_the_group_reads_the_order_on_the_document() {
    let store = Store::new().await;
    store.in_order().await;
    store.in_order().await;
    let group = store.group().await;
    let proposed = store
        .call(
            "operation.propose",
            json!({"goal": GOAL, "trace": group["key"], "type": "application-filing",
                "approvers": {"slot:applicant": ["clerk"], "outcome": ["clerk"]}}),
        )
        .await;
    let steps = proposed["candidate"]["operation_types"][0]["steps"]
        .as_array()
        .unwrap_or_else(|| panic!("steps in {proposed}"));
    let after = |name: &str| {
        steps
            .iter()
            .find(|step| step["name"] == name)
            .unwrap_or_else(|| panic!("step {name} in {proposed}"))["after"]
            .clone()
    };
    assert_eq!(after("prepare"), json!([]), "{proposed}");
    assert_eq!(after("sign"), json!(["prepare"]), "{proposed}");
    // prepare comes before submit through sign, so it is not stated twice.
    assert_eq!(after("submit"), json!(["sign"]), "{proposed}");

    // Each after line carries the observed source with the pair it read.
    let sources = proposed["sources"].as_array().expect("sources");
    let source = |step: &str, earlier: &str| {
        sources
            .iter()
            .find(|source| source["line"] == json!({"step": step, "after": earlier}))
            .unwrap_or_else(|| panic!("line {step} after {earlier} in {proposed}"))
            .clone()
    };
    let signed = source("sign", "prepare");
    assert_eq!(signed["observed"]["producer"], "traces", "{signed}");
    assert_eq!(signed["observed"]["n"], 2, "{signed}");
    let read = signed["observed"]["on_document_order"]
        .as_array()
        .unwrap_or_else(|| panic!("on_document_order in {signed}"));
    assert_eq!(read.len(), 1, "{signed}");
    assert_eq!(read[0]["earlier"]["act_type"], "prepare", "{signed}");
    assert_eq!(read[0]["later"]["act_type"], "sign", "{signed}");
    let submitted = source("submit", "sign");
    assert_eq!(
        submitted["observed"]["on_document_order"][0]["earlier"]["act_type"], "sign",
        "{submitted}"
    );
}

#[tokio::test]
async fn a_version_one_from_a_group_of_one_reads_no_order_on_the_document() {
    let store = Store::new().await;
    store.in_order().await;
    let group = store.group().await;
    let proposed = store
        .call(
            "operation.propose",
            json!({"goal": GOAL, "trace": group["key"], "type": "application-filing",
                "approvers": {"slot:applicant": ["clerk"], "outcome": ["clerk"]}}),
        )
        .await;
    for step in proposed["candidate"]["operation_types"][0]["steps"]
        .as_array()
        .unwrap_or_else(|| panic!("steps in {proposed}"))
    {
        assert_eq!(step["after"], json!([]), "{proposed}");
    }
}

#[tokio::test]
async fn differing_values_name_only_the_acts_of_each_change() {
    let store = Store::new().await;
    let operation = store.filing(&["a", "b"], &[]).await;
    for (change, document, amount, at) in [("first", "a", 120, D2), ("next", "b", 150, D3)] {
        store
            .call(
                "operation.record",
                json!({"operation": operation, "items": [
                    {"kind": "fact", "key": format!("fee-{document}"), "field": "permit fee",
                     "value": amount, "change": change, "observed_at": at},
                    {"kind": "act", "key": format!("read-{document}"), "act_type": "read",
                     "by": "applicant", "document": document, "change": change, "observed_at": at}
                ]}),
            )
            .await;
    }
    let args = json!({"operation": operation, "as_of": D5});
    let before = store.call("operation.check", args.clone()).await;
    let findings = before["findings"].as_array().unwrap();
    let differing: Vec<_> = findings
        .iter()
        .filter(|f| f["kind"] == "values_differ")
        .collect();
    assert_eq!(differing.len(), 1, "{before}");
    let finding = differing[0];
    assert_eq!(finding["field"], "permit fee");
    assert_eq!(finding["identity"], Value::Null);
    let values = finding["values"].as_array().unwrap();
    assert_eq!(values.len(), 2);
    for (i, (change, document, amount)) in
        [("first", "a", 120), ("next", "b", 150)].iter().enumerate()
    {
        assert_eq!(values[i]["value"], json!(amount));
        assert_eq!(values[i]["key"], format!("fee-{document}"));
        assert_eq!(values[i]["change"], json!(change));
        assert_eq!(values[i]["recorded_by"], "clerk-x");
        assert_eq!(values[i]["in_force"], i == 1);
        assert_eq!(
            values[i]["documents"],
            json!([{
                "act": format!("read-{document}"), "step": null,
                "document": document, "document_type": "application"
            }])
        );
    }
    let facts = store.call("operation.facts", args.clone()).await;
    assert_eq!(facts["facts"][0]["sequence"], values[1]["sequence"]);
    store
        .call(
            "operation.define",
            json!({"document": {
                "source_order": {"version": 1, "places": ["application"]}
            }}),
        )
        .await;
    assert_eq!(store.call("operation.check", args).await, before);
}
