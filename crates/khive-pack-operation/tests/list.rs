//! `operation.list` and `operation.get` (ADR-222 A15.5, Amendment 24) against an in-memory
//! store holding the joint filing of the acceptance cases and an office's own forms.

use std::collections::BTreeSet;

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::{SqlStatement, SqlValue};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "filing-types";
const OFFICE: &str = "local";
const D1: &str = "2030-01-01T00:00:00Z";
const D2: &str = "2030-01-02T00:00:00Z";
const D3: &str = "2030-01-03T00:00:00Z";
const D4: &str = "2030-01-04T00:00:00Z";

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
        let mut document: Value =
            serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
        // A status word, so an operation of the type can hold an observation.
        document["operation_types"][0]["status_words"] = json!(["rejected"]);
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
        let shown = items.to_string();
        self.clerk(
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await
        .unwrap_or_else(|e| panic!("record {shown}: {e}"));
    }

    async fn define(&self, document: Value) {
        let shown = document.to_string();
        self.clerk("operation.define", json!({"document": document}))
            .await
            .unwrap_or_else(|e| panic!("define {shown}: {e}"));
    }

    async fn load(&self, form: Value) {
        self.clerk("forms.load", json!({"document": form}))
            .await
            .unwrap_or_else(|e| panic!("forms.load: {e}"));
    }

    async fn get(&self, id: &str) -> Value {
        self.clerk("operation.get", json!({"id": id}))
            .await
            .unwrap_or_else(|e| panic!("get {id}: {e}"))
    }

    async fn list(&self, params: Value) -> Value {
        let shown = params.to_string();
        self.clerk("operation.list", params)
            .await
            .unwrap_or_else(|e| panic!("list {shown}: {e}"))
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

/// The office's permit, which asks the parcel number.
fn permit() -> Value {
    json!({
        "form_id": "PR-1",
        "revision": "2030-01",
        "title": "Permit",
        "source": {"url": "https://forms.example/PR-1.pdf", "sha256": "6".repeat(64)},
        "document_type": {"id": "permit", "name": "Permit", "origin": "applicant"},
        "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
        "terms": {"kinds": ["person"], "roles": ["applicant", "preparer"]},
        "fields": [{"name": "parcel number", "definition": "The number of the parcel.", "value_type": "text"}],
        "items": [{"label": "Field", "page": 1, "order": 1, "item_kind": "text",
            "about": "applicant", "filled_by": "applicant", "field": "parcel number"}]
    })
}

/// An operation opened with `opened` and no type: a site plan issued by applicant a1, then a
/// submission of the permit.
async fn permit_operation(store: &Store, opened: Value) -> String {
    let operation = store.open(opened).await;
    store
        .record(
            &operation,
            json!([
                {"kind": "binding", "key": "b1", "slot": "applicant", "identity": person("a1"),
                    "role": "applicant", "observed_at": D1},
                {"kind": "document", "key": "d1", "document_type": "site-plan",
                    "reference": "ref-d1", "digest": format!("sha256:{}", "3".repeat(64)),
                    "issued_by": person("a1"), "observed_at": D1},
                {"kind": "act", "key": "a1", "act_type": "submit", "by": "applicant",
                    "document_type": "permit", "observed_at": D2},
            ]),
        )
        .await;
    operation
}

fn ids(reply: &Value) -> Vec<String> {
    reply["headers"]
        .as_array()
        .unwrap_or_else(|| panic!("headers in {reply}"))
        .iter()
        .map(|header| {
            header["operation_id"]
                .as_str()
                .expect("operation id")
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn get_gives_one_header_and_answers_an_operation_it_does_not_read_as_unknown() {
    let store = Store::new().await;
    store
        .define(json!({"goal_list": {"version": 1,
            "goals": [{"term": "zoning permit"}, {"term": "renewal"}]}}))
        .await;
    store
        // rejected is also the joint filing's status word: on its typed operation the word
        // list gives it no meaning.
        .define(json!({"word_list": {"version": 1, "words": [
            {"word": "granted", "means": "reached"}, {"word": "rejected", "means": "abandoned"}]}}))
        .await;
    let parent = store.open(json!({})).await;
    let operation = store
        .open(json!({"goals": ["zoning permit"], "parent": parent, "observed_at": D1}))
        .await;
    store
        .record(
            &operation,
            json!([
                {"kind": "goal", "key": "g1", "goal": "renewal", "observed_at": D2},
                {"kind": "goal", "key": "g2", "goal": "zoning permit", "observed_at": D2},
                {"kind": "observation", "key": "o1", "word": "granted", "producer": "registry",
                    "observed_at": D3},
            ]),
        )
        .await;
    let header = store.get(&operation).await;
    // The mark of the last record is read on its own: its time is the time of the write.
    let mut held = header.clone();
    let mark = held.as_object_mut().expect("header is an object");
    let last_recorded_at = mark.remove("last_recorded_at").expect("last_recorded_at");
    assert!(last_recorded_at.is_string(), "{header}");
    let records = mark.remove("records").expect("records");
    assert!(records.as_u64().is_some_and(|n| n >= 3), "{header}");
    assert_eq!(
        held,
        json!({
            "operation_id": operation,
            "namespace": OFFICE,
            "type": null,
            "parent": parent,
            "opened_at": "2030-01-01T00:00:00.000000Z",
            "opened_unapproved": null,
            "as_of": null,
            "goals": ["zoning permit", "renewal"],
            "latest": {"word": "granted", "means": "reached",
                "observed_at": "2030-01-03T00:00:00.000000Z"},
        })
    );
    // list gives the same header.
    let listed = store.list(json!({"goal": "renewal"})).await;
    assert_eq!(listed, json!({"headers": [header], "next": null}));

    // A typed operation names its pinned version, and its status word carries no meaning.
    let typed = store
        .open(json!({"type": "joint-filing", "bindings": {"preparer": person("p")}}))
        .await;
    assert_eq!(store.get(&typed).await["latest"], Value::Null);
    store
        .record(
            &typed,
            json!([{"kind": "observation", "key": "o1", "word": "rejected",
                "producer": "registry", "observed_at": D1}]),
        )
        .await;
    let typed_header = store.get(&typed).await;
    assert_eq!(typed_header["type"]["namespace"], TYPES, "{typed_header}");
    assert_eq!(typed_header["type"]["id"], "joint-filing");
    assert_eq!(typed_header["type"]["version"], 1);
    assert!(typed_header["type"]["digest"].is_string(), "{typed_header}");
    assert_eq!(typed_header["goals"], json!([]));
    assert_eq!(typed_header["parent"], Value::Null);
    assert_eq!(
        typed_header["latest"],
        json!({"word": "rejected", "means": null, "observed_at": "2030-01-01T00:00:00.000000Z"})
    );

    // An unknown id and an operation in a namespace the call does not read get one answer.
    let unknown = store
        .clerk("operation.get", json!({"id": "no-such"}))
        .await
        .expect_err("unknown");
    let owner = RequestIdentity {
        namespace: "private-office".to_owned(),
        actor_id: Some("owner".to_owned()),
        ..Default::default()
    };
    let private = store
        .call(
            owner,
            "operation.open",
            json!({"namespace": "private-office"}),
        )
        .await
        .expect("opened in private-office")["operation_id"]
        .as_str()
        .expect("operation id")
        .to_owned();
    let hidden = store
        .clerk("operation.get", json!({"id": private}))
        .await
        .expect_err("not read");
    assert!(unknown.contains("no-such"), "{unknown}");
    assert_eq!(hidden, unknown.replace("no-such", &private));
    // list does not reach it either.
    assert!(!ids(&store.list(json!({})).await).contains(&private));
}

#[tokio::test]
async fn the_header_counts_the_records_and_names_the_time_of_the_last() {
    let store = Store::new().await;
    store
        .define(json!({"goal_list": {"version": 1, "goals": [{"term": "renewal"}]}}))
        .await;
    store
        .define(json!({"word_list": {"version": 1, "words": [
            {"word": "granted", "means": "reached"}, {"word": "rejected", "means": "abandoned"}]}}))
        .await;
    let operation = store.open(json!({})).await;
    let count = |header: &Value| {
        header["records"]
            .as_u64()
            .unwrap_or_else(|| panic!("records in {header}"))
    };
    let opened = store.get(&operation).await;
    let before = count(&opened);
    // An operation that holds no record has no time of a last one.
    assert_eq!(
        before == 0,
        opened["last_recorded_at"].is_null(),
        "{opened}"
    );

    // An observation is a record like any other, and so is a goal.
    store
        .record(
            &operation,
            json!([{"kind": "observation", "key": "o1", "word": "granted",
                "producer": "registry", "observed_at": D2}]),
        )
        .await;
    let first = store.get(&operation).await;
    assert_eq!(count(&first), before + 1, "{first}");
    let first_at = first["last_recorded_at"]
        .as_str()
        .unwrap_or_else(|| panic!("last_recorded_at in {first}"))
        .to_owned();
    store
        .record(
            &operation,
            json!([
                {"kind": "goal", "key": "g1", "goal": "renewal", "observed_at": D2},
                {"kind": "observation", "key": "o2", "word": "rejected",
                    "producer": "registry", "observed_at": D1},
            ]),
        )
        .await;
    let second = store.get(&operation).await;
    assert_eq!(count(&second), before + 3, "{second}");
    // The second observation is observed earlier, so latest stays as it was; the mark moves.
    assert_eq!(second["latest"], first["latest"], "{second}");
    let second_at = second["last_recorded_at"]
        .as_str()
        .unwrap_or_else(|| panic!("last_recorded_at in {second}"));
    assert!(
        second_at >= first_at.as_str(),
        "{first_at} then {second_at}"
    );

    // A replay of a record already held writes nothing, and the mark stays.
    store
        .record(
            &operation,
            json!([{"kind": "observation", "key": "o1", "word": "granted",
                "producer": "registry", "observed_at": D2}]),
        )
        .await;
    let replayed = store.get(&operation).await;
    assert_eq!(replayed["records"], second["records"], "{replayed}");
    assert_eq!(
        replayed["last_recorded_at"], second["last_recorded_at"],
        "{replayed}"
    );
    // list gives the same mark.
    let listed = store.list(json!({})).await;
    let listed = listed["headers"]
        .as_array()
        .and_then(|headers| {
            headers
                .iter()
                .find(|header| header["operation_id"] == operation.as_str())
        })
        .unwrap_or_else(|| panic!("{operation} in {listed}"));
    assert_eq!(listed, &replayed);
}

#[tokio::test]
async fn latest_is_the_observation_observed_last_and_means_reads_the_newest_word_list() {
    let store = Store::new().await;
    store
        .define(json!({"word_list": {"version": 1, "words": [
            {"word": "returned", "means": "sent_back"}, {"word": "granted", "means": "reached"}]}}))
        .await;
    let operation = store.open(json!({})).await;
    // Recorded first and observed last.
    store
        .record(
            &operation,
            json!([{"kind": "observation", "key": "o1", "word": "returned",
                "producer": "registry", "observed_at": D3}]),
        )
        .await;
    store
        .record(
            &operation,
            json!([{"kind": "observation", "key": "o2", "word": "granted",
                "producer": "registry", "observed_at": D2}]),
        )
        .await;
    let returned = |means: Value| json!({"word": "returned", "means": means, "observed_at": "2030-01-03T00:00:00.000000Z"});
    assert_eq!(
        store.get(&operation).await["latest"],
        returned(json!("sent_back"))
    );

    // A newer word list gives the word another meaning, and the header says so.
    store
        .define(json!({"word_list": {"version": 2, "words": [
            {"word": "returned", "means": "abandoned"}, {"word": "granted", "means": "reached"}]}}))
        .await;
    assert_eq!(
        store.get(&operation).await["latest"],
        returned(json!("abandoned"))
    );

    // One that no longer holds the word gives no meaning; the word recorded stays.
    store
        .define(json!({"word_list": {"version": 3, "words": [
            {"word": "granted", "means": "reached"}]}}))
        .await;
    assert_eq!(store.get(&operation).await["latest"], returned(Value::Null));
}

#[tokio::test]
async fn each_filter_selects_what_it_names_and_a_superseded_binding_selects_nothing() {
    let store = Store::new().await;
    store.load(site_plan()).await;
    store.load(permit()).await;
    store
        .define(json!({"goal_list": {"version": 1, "goals": [{"term": "zoning permit"}]}}))
        .await;
    let a = permit_operation(
        &store,
        json!({"goals": ["zoning permit"], "observed_at": D1}),
    )
    .await;
    let b = permit_operation(&store, json!({"observed_at": D2})).await;
    let c = store
        .open(
            json!({"type": "joint-filing", "bindings": {"preparer": person("p")},
            "observed_at": D3}),
        )
        .await;
    let d = store
        .open(json!({"goals": ["zoning permit"], "observed_at": D4}))
        .await;
    store
        .record(
            &d,
            json!([{"kind": "binding", "key": "b1", "slot": "applicant",
                "identity": person("a2"), "role": "applicant", "observed_at": D4}]),
        )
        .await;

    for (params, expected) in [
        (json!({}), vec![&a, &b, &c, &d]),
        (json!({"goal": "zoning permit"}), vec![&a, &d]),
        (json!({"goal": "renewal"}), vec![]),
        (json!({"typed": true}), vec![&c]),
        (json!({"typed": false}), vec![&a, &b, &d]),
        (json!({"identity": person("a1")}), vec![&a, &b]),
        (json!({"identity": person("p")}), vec![&c]),
        (json!({"identity": {"kind": "place", "key": "a1"}}), vec![]),
        (
            json!({"identity": person("a1"), "goal": "zoning permit"}),
            vec![&a],
        ),
        (json!({"opened_from": D2, "opened_to": D4}), vec![&b, &c]),
        (json!({"opened_from": D2, "typed": false}), vec![&b, &d]),
        (json!({"opened_to": D1}), vec![]),
    ] {
        let reply = store.list(params.clone()).await;
        let expected: Vec<String> = expected.into_iter().cloned().collect();
        assert_eq!(ids(&reply), expected, "{params}: {reply}");
    }

    // a's records imported twice under new ids, each with one more record: in one it
    // supersedes the binding of a1, in the control it supersedes nothing.
    const SUPERSEDED: &str = "0190f000-0000-7000-8000-000000000001";
    const KEPT: &str = "0190f000-0000-7000-8000-000000000002";
    let exported = store
        .clerk("operation.export_records", json!({"ids": [a]}))
        .await
        .expect("export");
    let records = exported["operations"][0]["records"]
        .as_array()
        .unwrap_or_else(|| panic!("records in {exported}"))
        .clone();
    let binding = records
        .iter()
        .find(|record| record["kind"] == "binding")
        .expect("the binding")["sequence"]
        .clone();
    let mut again = records
        .iter()
        .find(|record| record["kind"] == "document")
        .expect("the document")
        .clone();
    again["sequence"] = json!(records.len() + 1);
    again["caller_key"] = json!("d1-again");
    for (id, supersedes) in [(KEPT, Value::Null), (SUPERSEDED, binding)] {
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
            .await
            .unwrap_or_else(|e| panic!("import {id}: {e}"));
    }
    let bound: BTreeSet<String> = ids(&store.list(json!({"identity": person("a1")})).await)
        .into_iter()
        .collect();
    assert_eq!(
        bound,
        BTreeSet::from([a.clone(), b.clone(), KEPT.to_owned()]),
        "the operation whose only binding of a1 is superseded is not selected"
    );
    // The superseded operation is still listed without the identity filter.
    let all: BTreeSet<String> = ids(&store.list(json!({})).await).into_iter().collect();
    assert!(all.contains(SUPERSEDED), "{all:?}");
}

/// type selects the operations opened with that type id and parent the operations opened under
/// that operation; neither selects an operation of another type or another parent.
#[tokio::test]
async fn type_and_parent_select_what_they_name() {
    let store = Store::new().await;
    store.load(site_plan()).await;
    store.load(permit()).await;
    let parent = permit_operation(&store, json!({"observed_at": D1})).await;
    let typed = store
        .open(
            json!({"type": "joint-filing", "bindings": {"preparer": person("p")},
            "observed_at": D2}),
        )
        .await;
    let child = store
        .open(json!({"parent": parent, "observed_at": D3}))
        .await;
    for (params, expected) in [
        (json!({"type": "joint-filing"}), vec![&typed]),
        (json!({"type": "renewal"}), vec![]),
        (json!({"parent": parent}), vec![&child]),
        (json!({"parent": typed}), vec![]),
        (json!({"type": "joint-filing", "parent": parent}), vec![]),
        (json!({}), vec![&parent, &typed, &child]),
    ] {
        let reply = store.list(params.clone()).await;
        let expected: Vec<String> = expected.into_iter().cloned().collect();
        assert_eq!(ids(&reply), expected, "{params}: {reply}");
    }
}

/// identity narrows the operations operation.traces reads: an operation whose only binding of the
/// identity is superseded is not read, and the cap of 10,000 operations counts what is left after
/// the filter.
#[tokio::test]
async fn traces_read_only_the_operations_where_the_identity_stays_bound() {
    const SUPERSEDED: &str = "0190f000-0000-7000-8000-000000000011";
    let store = Store::new().await;
    store.load(site_plan()).await;
    store.load(permit()).await;
    let kept = permit_operation(&store, json!({"observed_at": D1})).await;

    // kept's records imported under a new id with one more record, which supersedes the binding.
    let exported = store
        .clerk("operation.export_records", json!({"ids": [kept]}))
        .await
        .expect("export");
    let records = exported["operations"][0]["records"]
        .as_array()
        .unwrap_or_else(|| panic!("records in {exported}"))
        .clone();
    let mut again = records
        .iter()
        .find(|record| record["kind"] == "document")
        .expect("the document")
        .clone();
    again["sequence"] = json!(records.len() + 1);
    again["caller_key"] = json!("d1-again");
    again["supersedes_sequence"] = records
        .iter()
        .find(|record| record["kind"] == "binding")
        .expect("the binding")["sequence"]
        .clone();
    let mut document = exported.clone();
    document["operations"][0]["operation_id"] = json!(SUPERSEDED);
    document["operations"][0]["records"]
        .as_array_mut()
        .expect("records")
        .push(again);
    store
        .clerk("operation.import_records", json!({"document": document}))
        .await
        .unwrap_or_else(|e| panic!("import: {e}"));

    let matched = |reply: &Value| {
        reply["matched"]
            .as_u64()
            .unwrap_or_else(|| panic!("matched in {reply}"))
    };
    let traces = |params: Value| store.clerk("operation.traces", params);
    let all = traces(json!({})).await.expect("traces");
    assert_eq!(matched(&all), 2, "{all}");
    let bound = traces(json!({"identity": person("a1")}))
        .await
        .expect("traces of a1");
    assert_eq!(matched(&bound), 1, "{bound}");

    // With 10,002 operations held, a read of all of them is refused, and the identity, applied
    // before the cap, still reads the one operation where it stays bound.
    let bare = store.open(json!({"observed_at": D3})).await;
    let exported = store
        .clerk("operation.export_records", json!({"ids": [bare]}))
        .await
        .expect("export");
    let template = exported["operations"][0].clone();
    let mut document = exported.clone();
    document["operations"] = Value::Array(
        (0..9_999u32)
            .map(|index| {
                let mut operation = template.clone();
                operation["operation_id"] = json!(format!("0190f000-0000-7000-9000-{index:012x}"));
                operation
            })
            .collect(),
    );
    store
        .clerk("operation.import_records", json!({"document": document}))
        .await
        .unwrap_or_else(|e| panic!("import: {e}"));
    let refused = traces(json!({}))
        .await
        .expect_err("more than 10,000 operations");
    assert!(refused.contains("traces_too_large"), "{refused}");
    let bound = traces(json!({"identity": person("a1")}))
        .await
        .expect("the identity narrows the read before the cap");
    assert_eq!(matched(&bound), 1, "{bound}");
}

#[tokio::test]
async fn pages_walk_the_list_in_order_across_equal_opened_times() {
    let store = Store::new().await;
    let mut opened = Vec::new();
    for at in [D1, D2, D2, D3, D4] {
        let id = store.open(json!({"observed_at": at})).await;
        opened.push((at, id));
    }
    opened.sort();
    let all: Vec<String> = opened.into_iter().map(|(_, id)| id).collect();
    let whole = store.list(json!({})).await;
    assert_eq!(ids(&whole), all);
    assert_eq!(whole["next"], Value::Null);

    // Pages of two end between the two operations opened at D2.
    let mut walked = Vec::new();
    let mut sizes = Vec::new();
    let mut page = json!({"size": 2});
    loop {
        let reply = store.list(json!({"page": page})).await;
        let got = ids(&reply);
        sizes.push(got.len());
        walked.extend(got);
        match reply["next"].as_str() {
            Some(next) => page = json!({"size": 2, "after": next}),
            None => break,
        }
        assert!(sizes.len() < 10, "the walk ends: {sizes:?}");
    }
    assert_eq!(sizes, [2, 2, 1]);
    assert_eq!(walked, all);

    for (params, says) in [
        (json!({"page": {"size": 0}}), "page.size"),
        (json!({"page": {"size": 201}}), "page.size"),
        (json!({"page": {"after": "x"}}), "page.after"),
        (json!({"page": {"after": "12"}}), "page.after"),
        (json!({"page": {"after": "-1:x"}}), "page.after"),
        (json!({"page": {"from": 1}}), "unknown member"),
        (
            json!({"opened_from": D2, "opened_to": D2}),
            "opened_from must be earlier",
        ),
        (json!({"voided": "keep"}), "voided is read only with trace"),
    ] {
        let refused = store
            .clerk("operation.list", params.clone())
            .await
            .expect_err("invalid");
        assert!(refused.contains(says), "{params}: {refused}");
    }
}

#[tokio::test]
async fn a_trace_key_selects_its_group_under_the_mode_it_was_taken_in() {
    let store = Store::new().await;
    store.load(site_plan()).await;
    store.load(permit()).await;
    let first = permit_operation(&store, json!({"observed_at": D1})).await;
    // An operation with no records traces to another key.
    store.open(json!({"observed_at": D2})).await;
    let second = permit_operation(&store, json!({"observed_at": D3})).await;
    let traces = store
        .clerk("operation.traces", json!({}))
        .await
        .expect("traces");
    let key = traces["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .find(|group| group["n"] == 2)
        .unwrap_or_else(|| panic!("the permit group in {traces}"))["key"]
        .as_str()
        .expect("key")
        .to_owned();
    let both = vec![first.clone(), second.clone()];
    assert_eq!(ids(&store.list(json!({"trace": key})).await), both);
    assert_eq!(
        ids(&store.list(json!({"trace": key, "voided": "keep"})).await),
        both
    );

    // One header a page: the walk passes the operation of the other key.
    let mut walked = Vec::new();
    let mut page = json!({"size": 1});
    for _ in 0..5 {
        let reply = store.list(json!({"trace": key, "page": page})).await;
        walked.extend(ids(&reply));
        match reply["next"].as_str() {
            Some(next) => page = json!({"size": 1, "after": next}),
            None => break,
        }
    }
    assert_eq!(walked, both);

    // The same key under the other mode selects nothing.
    let dropped = store.list(json!({"trace": key, "voided": "drop"})).await;
    assert_eq!(dropped, json!({"headers": [], "next": null}));
}

#[tokio::test]
async fn identity_filter_reads_legacy_colon_kinds_without_conflating_keys() {
    let store = Store::new().await;
    let legacy = store.open(json!({})).await;
    // Simulate a binding already stored by an older release. Current write admission
    // intentionally refuses this kind, while list must still locate the record.
    let payload = json!({"kind": "binding", "slot": "applicant", "role": "applicant",
        "identity": {"kind": "person:dept", "key": "boss"}});
    let mut writer = store._runtime.sql().writer().await.expect("sql writer");
    writer
        .execute(SqlStatement::new(
            "INSERT INTO operation_records (operation_id, sequence, namespace, kind, caller_key, \
         payload_digest, payload_bytes, observed_at_us, recorded_at_us) \
         VALUES (?1, 1, ?2, 'binding', 'legacy-binding', 'legacy-digest', ?3, 0, 0)",
            vec![
                SqlValue::Text(legacy.clone()),
                SqlValue::Text(OFFICE.to_owned()),
                SqlValue::Blob(serde_json::to_vec(&payload).expect("payload")),
            ],
        ))
        .await
        .expect("insert legacy binding");
    drop(writer);

    // Both identities have the same colon-joined rendering but are separate kind/key pairs.
    let current = store
        .open(json!({"type": "joint-filing", "bindings": {
            "applicant": person("dept:boss")
        }}))
        .await;
    assert_eq!(
        ids(&store
            .list(json!({"identity": {"kind": "person:dept", "key": "boss"}}))
            .await),
        vec![legacy]
    );
    assert_eq!(
        ids(&store.list(json!({"identity": person("dept:boss")})).await),
        vec![current]
    );

    for identity in [
        json!({"kind": " ", "key": "boss"}),
        json!({"kind": "person:dept", "key": " "}),
    ] {
        let error = store
            .clerk("operation.list", json!({"identity": identity}))
            .await
            .expect_err("empty identity refused");
        assert!(
            error.contains("identity kind and key must not be empty"),
            "{error}"
        );
    }
}
