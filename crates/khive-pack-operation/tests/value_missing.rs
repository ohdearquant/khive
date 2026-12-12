//! Values a form line asks of an operation (ADR-222 Amendment 12), run against an in-memory
//! store with the kg, forms and operation packs installed.
//!
//! The account move's transfer form asks the owner's legal name and the number of each account,
//! all filled by the owner. While a step that acts on the form has no act, a required line with
//! no fact for its identity and field is one `value_missing` item; a line the form's rules do not
//! ask, or whose slot is unbound, gives no item and is counted. The building permit's
//! application asks whether the applicant owns the property, and only a `no` asks the owner's
//! lines and the letter of authority.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, RuntimeError, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "transfer-types";
const WRITER: &str = "preparer-1";
const TRANSFER: &str = "account-move";
const ACCOUNT_MOVE: &str = include_str!("fixtures/domain-account-move.json");
const NAME: &str = "legal-name";
const NUMBER: &str = "account-number";
const PERMIT: &str = include_str!("fixtures/domain-building-permit.json");
const OWNS: &str = "applicant is the property owner";
const LETTER: &str = "letter-of-authority";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

impl Store {
    fn new() -> Self {
        let packs = vec!["kg".into(), "forms".into(), OperationPack::NAME.into()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some(WRITER.into()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(WRITER.into()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("register packs");
        let registry = builder.build().expect("verb registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("install schema");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            _runtime: runtime,
        }
    }

    /// A call published in the type namespace (forms and types), or made by the writer, who
    /// reads that namespace.
    async fn dispatch(
        &self,
        verb: &str,
        mut params: Value,
        publish: bool,
    ) -> Result<Value, RuntimeError> {
        let identity = if publish {
            params["namespace"] = json!(TYPES);
            RequestIdentity {
                namespace: TYPES.into(),
                actor_id: Some("type-author".into()),
                ..Default::default()
            }
        } else {
            RequestIdentity {
                namespace: "local".into(),
                actor_id: Some(WRITER.into()),
                visible_namespaces: vec![TYPES.into()],
                ..Default::default()
            }
        };
        self.registry
            .dispatch_with_identity(verb, params, Some(identity))
            .await
    }

    async fn call(&self, verb: &str, params: Value, publish: bool) -> Value {
        self.dispatch(verb, params.clone(), publish)
            .await
            .unwrap_or_else(|error| panic!("{verb} {params}: {error}"))
    }

    async fn load(&self, document: Value) {
        let loaded = self
            .call("forms.load", json!({ "document": document }), true)
            .await;
        assert_eq!(loaded["loaded"], true, "{loaded}");
    }

    async fn define(&self, operation_type: Value) {
        self.call(
            "operation.define",
            json!({"document": {"operation_types": [operation_type]}}),
            true,
        )
        .await;
    }

    /// Opens an operation of `type_id` with `bindings`, records `records` one by one, and reads
    /// its frontier.
    async fn frontier(
        &self,
        type_id: &str,
        bindings: Value,
        records: Vec<Value>,
        group_by: Option<&str>,
    ) -> Value {
        let opened = self
            .call(
                "operation.open",
                json!({"type": type_id, "bindings": bindings}),
                false,
            )
            .await;
        let operation = opened["operation_id"].as_str().expect("operation id");
        for record in records {
            self.call(
                "operation.record",
                json!({"operation": operation, "items": [record]}),
                false,
            )
            .await;
        }
        let mut params = json!({ "operation": operation });
        if let Some(group_by) = group_by {
            params["group_by"] = json!(group_by);
        }
        self.call("operation.frontier", params, false).await
    }
}

fn who(kind: &str, key: &str) -> Value {
    json!({"kind": kind, "key": key})
}

fn fact(key: &str, field: &str, value: Value, identity: Option<Value>) -> Value {
    let mut item = json!({"kind": "fact", "key": key, "field": field, "value": value});
    if let Some(identity) = identity {
        item["identity"] = identity;
    }
    item
}

fn binding(key: &str, slot: &str, identity: Value) -> Value {
    json!({"kind": "binding", "key": key, "slot": slot, "identity": identity})
}

fn of_kind<'a>(view: &'a Value, kind: &str) -> Vec<&'a Value> {
    view["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["kind"] == kind)
        .collect()
}

fn fields_missing(view: &Value) -> Vec<(String, Value)> {
    of_kind(view, "value_missing")
        .into_iter()
        .map(|item| {
            (
                item["field"].as_str().unwrap_or_default().to_owned(),
                item["line"]["row"].clone(),
            )
        })
        .collect()
}

fn account_move() -> Value {
    serde_json::from_str(ACCOUNT_MOVE).expect("fixture A")
}

/// Fixture A's transfer form: the owner's legal name and each account's number, required and
/// filled by the owner.
fn transfer_form() -> Value {
    let fixture = account_move();
    let case = fixture["cases"]
        .as_array()
        .expect("account-move cases")
        .iter()
        .find(|case| case["row"] == "6892-4.9-14")
        .expect("account-move transfer form case");
    let load = case["setup"]
        .as_array()
        .expect("transfer form setup")
        .iter()
        .find(|step| step["verb"] == "forms.load")
        .expect("transfer form load");
    load["args"]["document"].clone()
}

/// Fixture A's account move: the owner fills and signs the transfer form and attaches a
/// statement, the receiving institution acknowledges and the delivering institution releases.
fn transfer_type() -> Value {
    account_move()["document"]["operation_types"][0].clone()
}

fn all_bound() -> Value {
    json!({
        "owner": who("person", "owner-1"),
        "delivering-institution": who("institution", "bank-a"),
        "delivering-account": who("account", "a-1"),
        "receiving-institution": who("institution", "bank-b"),
        "receiving-account": who("account", "b-1")
    })
}

async fn transfer_store(form: Value, operation_type: Value) -> Store {
    let store = Store::new();
    store.load(form).await;
    store.define(operation_type).await;
    store
}

#[tokio::test]
async fn only_the_owner_bound_gives_the_owners_line_and_waits_on_the_accounts() {
    let store = transfer_store(transfer_form(), transfer_type()).await;
    let view = store
        .frontier(
            TRANSFER,
            json!({"owner": who("person", "owner-1")}),
            vec![],
            None,
        )
        .await;
    let missing = of_kind(&view, "value_missing");
    assert_eq!(missing.len(), 1, "{view}");
    let item = missing[0];
    assert_eq!(item["field"], NAME, "{item}");
    assert_eq!(item["subject"], "owner", "{item}");
    assert_eq!(item["slot"], "owner", "{item}");
    assert_eq!(item["identity"], who("person", "owner-1"), "{item}");
    assert_eq!(
        item["supplier"],
        json!({"slot": "owner", "identity": who("person", "owner-1")}),
        "{item}"
    );
    assert_eq!(
        item["steps"],
        json!(["fill-transfer-form", "sign-transfer-form"]),
        "{item}"
    );
    assert_eq!(
        item["line"],
        json!({"form": "TR-1", "revision": "2030-01", "necessity": "required",
            "items": item["line"]["items"].clone()}),
        "{item}"
    );
    assert_eq!(
        item["line"]["items"][0]["label"], "Owner legal name",
        "{item}"
    );
    // Each required slot unbound gives one item: the institutions through the steps they hold,
    // the accounts through the transfer form's lines that wait on them.
    let unbound: Vec<&Value> = of_kind(&view, "slot_unbound")
        .into_iter()
        .map(|item| &item["slot"])
        .collect();
    assert_eq!(
        unbound,
        [
            &json!("receiving-institution"),
            &json!("delivering-institution"),
            &json!("delivering-account"),
            &json!("receiving-account")
        ],
        "{view}"
    );
    for item in &of_kind(&view, "slot_unbound")[2..] {
        assert_eq!(
            item["holds_steps"],
            json!(["fill-transfer-form", "sign-transfer-form"]),
            "{item}"
        );
    }
    assert_eq!(
        view["lines_waiting"],
        json!({"slot_unbound": 2, "subject_unresolved": 0, "line_without_field": 0, "row_unbound": 0}),
        "{view}"
    );
    assert_eq!(
        view["lines_not_asked"],
        json!({"rule": 0, "optional_slot_unbound": 0, "not_this_type": 0}),
        "{view}"
    );
    // The item is grouped under the owner beside the owner's acts.
    let owner = view["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .find(|group| group["supplier"]["slot"] == "owner")
        .expect("owner group");
    assert!(
        owner["items"]
            .as_array()
            .expect("group items")
            .iter()
            .any(|member| member["kind"] == "value_missing"),
        "{owner}"
    );
}

#[tokio::test]
async fn every_value_recorded_leaves_only_the_acts() {
    let store = transfer_store(transfer_form(), transfer_type()).await;
    let records = vec![
        fact(
            "name",
            NAME,
            json!("Example Owner"),
            Some(who("person", "owner-1")),
        ),
        fact("from", NUMBER, json!("A-1"), Some(who("account", "a-1"))),
        fact("to", NUMBER, json!("B-1"), Some(who("account", "b-1"))),
    ];
    let view = store.frontier(TRANSFER, all_bound(), records, None).await;
    let kinds: Vec<&Value> = view["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| &item["kind"])
        .collect();
    assert!(kinds.iter().all(|kind| *kind == "act_owed"), "{view}");
    let owner = view["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .find(|group| group["supplier"]["slot"] == "owner")
        .expect("owner group");
    let steps: Vec<&Value> = owner["items"]
        .as_array()
        .expect("group items")
        .iter()
        .map(|item| &item["step"])
        .collect();
    assert_eq!(
        steps,
        [
            &json!("fill-transfer-form"),
            &json!("sign-transfer-form"),
            &json!("attach-delivering-account-statement")
        ],
        "{view}"
    );
}

#[tokio::test]
async fn two_live_facts_that_differ_give_no_value_missing() {
    let store = transfer_store(transfer_form(), transfer_type()).await;
    let owner = Some(who("person", "owner-1"));
    let records = vec![
        fact(
            "name-from-statement",
            NAME,
            json!("Example Owner"),
            owner.clone(),
        ),
        fact("name-from-passport", NAME, json!("E. Owner"), owner),
        fact("from", NUMBER, json!("A-1"), Some(who("account", "a-1"))),
        fact("to", NUMBER, json!("B-1"), Some(who("account", "b-1"))),
    ];
    let view = store.frontier(TRANSFER, all_bound(), records, None).await;
    assert!(of_kind(&view, "value_missing").is_empty(), "{view}");
}

#[tokio::test]
async fn an_optional_slot_unbound_is_not_asked_until_bound() {
    let mut operation_type = transfer_type();
    operation_type["slots"][4]["required"] = json!(false);
    let store = transfer_store(transfer_form(), operation_type).await;
    let mut bindings = all_bound();
    bindings
        .as_object_mut()
        .expect("bindings")
        .remove("receiving-account");
    let records = vec![
        fact(
            "name",
            NAME,
            json!("Example Owner"),
            Some(who("person", "owner-1")),
        ),
        fact("from", NUMBER, json!("A-1"), Some(who("account", "a-1"))),
    ];
    let view = store
        .frontier(TRANSFER, bindings, records.clone(), None)
        .await;
    assert!(of_kind(&view, "value_missing").is_empty(), "{view}");
    assert_eq!(
        view["lines_not_asked"],
        json!({"rule": 0, "optional_slot_unbound": 1, "not_this_type": 0}),
        "{view}"
    );
    let mut bound = records;
    bound.push(binding(
        "bind-to",
        "receiving-account",
        who("account", "b-1"),
    ));
    let mut bindings = all_bound();
    bindings
        .as_object_mut()
        .expect("bindings")
        .remove("receiving-account");
    let view = store.frontier(TRANSFER, bindings, bound, None).await;
    assert_eq!(
        fields_missing(&view),
        [(NUMBER.to_owned(), Value::Null)],
        "{view}"
    );
    assert_eq!(
        of_kind(&view, "value_missing")[0]["identity"],
        who("account", "b-1"),
        "{view}"
    );
    assert_eq!(
        view["lines_not_asked"]["optional_slot_unbound"], 0,
        "{view}"
    );
}

#[tokio::test]
async fn a_line_known_to_the_receiving_institution_is_grouped_under_it() {
    let mut form = transfer_form();
    form["items"][2]["known_to"] = json!("receiving-institution");
    let store = transfer_store(form, transfer_type()).await;
    let records = vec![
        fact(
            "name",
            NAME,
            json!("Example Owner"),
            Some(who("person", "owner-1")),
        ),
        fact("from", NUMBER, json!("A-1"), Some(who("account", "a-1"))),
    ];
    let view = store
        .frontier(TRANSFER, all_bound(), records, Some("supplier"))
        .await;
    let missing = of_kind(&view, "value_missing");
    assert_eq!(missing.len(), 1, "{view}");
    let supplier =
        json!({"slot": "receiving-institution", "identity": who("institution", "bank-b")});
    assert_eq!(missing[0]["supplier"], supplier, "{view}");
    let group = view["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .find(|group| group["supplier"] == supplier)
        .expect("receiving institution group");
    assert!(
        group["items"]
            .as_array()
            .expect("group items")
            .iter()
            .any(|member| member["kind"] == "value_missing"),
        "{group}"
    );
    assert!(
        view["groups"]
            .as_array()
            .expect("groups")
            .iter()
            .filter(|group| group["supplier"]["slot"] == "owner")
            .all(|group| group["items"]
                .as_array()
                .expect("group items")
                .iter()
                .all(|member| member["kind"] != "value_missing")),
        "{view}"
    );
}

#[tokio::test]
async fn a_line_known_to_a_subject_with_no_slot_names_that_subject() {
    // The line is known to a custodian no slot of the type takes; its filled_by subject, the
    // owner, resolves. The supplier names the custodian and never falls back to the owner.
    let mut form = transfer_form();
    form["terms"]["roles"]
        .as_array_mut()
        .expect("roles")
        .push(json!("custodian"));
    form["subjects"]
        .as_array_mut()
        .expect("subjects")
        .push(json!({"id": "custodian", "kind": "institution", "role": "custodian"}));
    form["items"][2]["known_to"] = json!("custodian");
    let store = transfer_store(form, transfer_type()).await;
    let records = vec![
        fact(
            "name",
            NAME,
            json!("Example Owner"),
            Some(who("person", "owner-1")),
        ),
        fact("from", NUMBER, json!("A-1"), Some(who("account", "a-1"))),
    ];
    let view = store
        .frontier(TRANSFER, all_bound(), records, Some("supplier"))
        .await;
    let missing = of_kind(&view, "value_missing");
    assert_eq!(missing.len(), 1, "{view}");
    assert_eq!(missing[0]["slot"], "receiving-account", "{view}");
    assert_eq!(
        missing[0]["supplier"],
        json!({"subject": "custodian"}),
        "{view}"
    );
    assert!(
        view["groups"]
            .as_array()
            .expect("groups")
            .iter()
            .filter(|group| group["supplier"]["slot"] == "owner")
            .all(|group| group["items"]
                .as_array()
                .expect("group items")
                .iter()
                .all(|member| member["kind"] != "value_missing")),
        "{view}"
    );
}

#[tokio::test]
async fn a_type_that_does_not_declare_a_lines_field_marks_its_item() {
    let mut operation_type = transfer_type();
    operation_type["facts"] = json!([{"field": NAME, "slot": "owner", "json_type": "string"}]);
    let store = transfer_store(transfer_form(), operation_type).await;
    let view = store.frontier(TRANSFER, all_bound(), vec![], None).await;
    let declared: Vec<(Value, Value)> = of_kind(&view, "value_missing")
        .into_iter()
        .map(|item| (item["field"].clone(), item["fact_declared"].clone()))
        .collect();
    assert_eq!(
        declared,
        [
            (json!(NAME), Value::Null),
            (json!(NUMBER), json!(false)),
            (json!(NUMBER), json!(false))
        ],
        "{view}"
    );
}

#[tokio::test]
async fn a_required_line_bound_to_no_field_waits() {
    let mut form = transfer_form();
    form["items"].as_array_mut().expect("items").push(json!({
        "label": "Reason for the move", "page": 1, "order": 4, "item_kind": "text",
        "about": "owner", "filled_by": "owner", "necessity": "required"
    }));
    let store = transfer_store(form, transfer_type()).await;
    let records = vec![
        fact(
            "name",
            NAME,
            json!("Example Owner"),
            Some(who("person", "owner-1")),
        ),
        fact("from", NUMBER, json!("A-1"), Some(who("account", "a-1"))),
        fact("to", NUMBER, json!("B-1"), Some(who("account", "b-1"))),
    ];
    let view = store.frontier(TRANSFER, all_bound(), records, None).await;
    assert!(of_kind(&view, "value_missing").is_empty(), "{view}");
    assert_eq!(view["lines_waiting"]["line_without_field"], 1, "{view}");
}

/// A joint form: one line about each holder of a repeating slot, printed `rows` times.
async fn joint_store(rows: u64, necessity: &str) -> Store {
    let store = Store::new();
    store
        .load(json!({
            "form_id": "JH-1",
            "revision": "2030-01",
            "title": "Joint holders",
            "source": {"url": "https://forms.example/JH-1.pdf", "sha256": "5".repeat(64)},
            "document_type": {"id": "joint-holders", "name": "Joint holders", "origin": "applicant"},
            "terms": {"kinds": ["party"], "roles": ["holder"]},
            "subjects": [{"id": "holder", "kind": "party", "role": "holder", "repeats": rows}],
            "fields": [{"name": NAME, "definition": "The name a party is registered under.", "value_type": "text"}],
            "items": [{"label": "Holder name", "page": 1, "order": 1, "item_kind": "text",
                "about": "holder", "field": NAME, "filled_by": "holder", "necessity": necessity}]
        }))
        .await;
    store
        .define(json!({
            "id": "joint",
            "version": 1,
            "slots": [{"name": "holder", "kind": "party", "role": "holder", "repeats": true}],
            "steps": [{"name": "sign", "by": "holder", "act": "sign", "document_type": "joint-holders",
                "outcome": true}]
        }))
        .await;
    store
}

fn two_holders() -> Vec<Value> {
    vec![
        binding("first", "holder", who("person", "holder-1")),
        binding("second", "holder", who("person", "holder-2")),
    ]
}

#[tokio::test]
async fn a_repeating_slot_misses_the_row_of_the_identity_with_no_fact() {
    let store = joint_store(2, "required").await;
    let mut records = two_holders();
    records.push(fact(
        "one",
        NAME,
        json!("Ada"),
        Some(who("person", "holder-1")),
    ));
    let view = store.frontier("joint", json!({}), records, None).await;
    let missing = of_kind(&view, "value_missing");
    assert_eq!(missing.len(), 1, "{view}");
    assert_eq!(missing[0]["line"]["row"], 2, "{view}");
    assert_eq!(missing[0]["identity"], who("person", "holder-2"), "{view}");
}

#[tokio::test]
async fn rows_past_the_bound_identities_are_counted_once() {
    let store = joint_store(3, "required").await;
    let mut records = two_holders();
    records.push(fact(
        "one",
        NAME,
        json!("Ada"),
        Some(who("person", "holder-1")),
    ));
    records.push(fact(
        "two",
        NAME,
        json!("Grace"),
        Some(who("person", "holder-2")),
    ));
    let view = store.frontier("joint", json!({}), records, None).await;
    assert!(of_kind(&view, "value_missing").is_empty(), "{view}");
    assert_eq!(view["lines_waiting"]["row_unbound"], 1, "{view}");
}

#[tokio::test]
async fn one_row_answers_a_line_that_needs_at_least_one() {
    let store = joint_store(2, "at_least_one_row").await;
    let mut records = two_holders();
    records.push(fact(
        "one",
        NAME,
        json!("Ada"),
        Some(who("person", "holder-1")),
    ));
    let view = store.frontier("joint", json!({}), records, None).await;
    assert!(of_kind(&view, "value_missing").is_empty(), "{view}");
    let store = joint_store(2, "at_least_one_row").await;
    let view = store
        .frontier("joint", json!({}), two_holders(), None)
        .await;
    let missing = of_kind(&view, "value_missing");
    assert_eq!(missing.len(), 1, "{view}");
    assert_eq!(
        missing[0]["line"]["necessity"], "at_least_one_row",
        "{view}"
    );
    assert!(missing[0].get("identity").is_none(), "{view}");
    assert!(missing[0]["line"].get("row").is_none(), "{view}");
}

async fn conditional_names_store(rows: u64, repeats: bool, stored: &str, effective: &str) -> Store {
    let store = Store::new();
    store
        .load(json!({
            "form_id": "CN-1",
            "revision": "2030-01",
            "title": "Conditional holder names",
            "source": {"url": "https://forms.example/CN-1.pdf", "sha256": "5".repeat(64)},
            "document_type": {"id": "conditional-names", "name": "Conditional holder names", "origin": "applicant"},
            "terms": {"kinds": ["party"], "roles": ["holder"]},
            "subjects": [{"id": "holder", "kind": "party", "role": "holder", "repeats": rows}],
            "fields": [
                {"name": "gate", "definition": "Whether names are needed", "value_type": "text"},
                {"name": NAME, "definition": "The holder's name", "value_type": "text"}
            ],
            "items": [
                {"label": "Gate", "page": 1, "order": 1, "item_kind": "text",
                    "about": "holder", "field": "gate", "filled_by": "holder", "necessity": "optional"},
                {"label": "Holder name", "page": 1, "order": 2, "item_kind": "text",
                    "about": "holder", "field": NAME, "filled_by": "holder", "necessity": stored}
            ],
            "rules": [{"text": "When Gate is answered, the names have this necessity", "page": 1,
                "depends_on": [{"field": "gate"}], "enables": [{"item": "Holder name"}],
                "necessity": effective}]
        }))
        .await;
    store
        .define(json!({
            "id": "conditional-names", "version": 1,
            "slots": [{"name": "holder", "kind": "party", "role": "holder", "repeats": repeats}],
            "steps": [{"name": "sign", "by": "holder", "act": "sign",
                "document_type": "conditional-names", "outcome": true}]
        }))
        .await;
    store
}

async fn conditional_names_frontier(
    rows: u64,
    repeats: bool,
    stored: &str,
    effective: &str,
) -> Value {
    let store = conditional_names_store(rows, repeats, stored, effective).await;
    let mut records = if repeats {
        two_holders()
    } else {
        vec![binding("first", "holder", who("person", "holder-1"))]
    };
    records.push(fact(
        "gate",
        "gate",
        json!("yes"),
        Some(who("person", "holder-1")),
    ));
    store
        .frontier("conditional-names", json!({}), records, None)
        .await
}

#[tokio::test]
async fn a_rule_making_a_scalar_line_required_keeps_its_identity() {
    let view = conditional_names_frontier(1, false, "optional", "required").await;
    let missing = of_kind(&view, "value_missing");
    assert_eq!(missing.len(), 1, "{view}");
    assert_eq!(missing[0]["field"], NAME, "{view}");
    assert_eq!(missing[0]["line"]["necessity"], "required", "{view}");
    assert_eq!(missing[0]["identity"], who("person", "holder-1"), "{view}");
    assert_eq!(
        missing[0]["supplier"]["identity"],
        who("person", "holder-1"),
        "{view}"
    );
}

#[tokio::test]
async fn a_rule_making_each_row_required_counts_unbound_rows() {
    let view = conditional_names_frontier(3, true, "optional", "required").await;
    let missing = of_kind(&view, "value_missing");
    assert_eq!(missing.len(), 2, "{view}");
    for (row, identity) in [
        (1, who("person", "holder-1")),
        (2, who("person", "holder-2")),
    ] {
        let item = missing
            .iter()
            .find(|item| item["line"]["row"] == row)
            .unwrap();
        assert_eq!(item["field"], NAME, "{view}");
        assert_eq!(item["line"]["necessity"], "required", "{view}");
        assert_eq!(item["identity"], identity, "{view}");
        assert_eq!(item["supplier"]["identity"], identity, "{view}");
    }
    assert_eq!(view["lines_waiting"]["row_unbound"], 1, "{view}");
}

#[tokio::test]
async fn a_rule_needing_any_row_does_not_assign_a_holder() {
    let view = conditional_names_frontier(3, true, "required", "at_least_one_row").await;
    let missing = of_kind(&view, "value_missing");
    assert_eq!(missing.len(), 1, "{view}");
    assert_eq!(missing[0]["field"], NAME, "{view}");
    assert_eq!(
        missing[0]["line"]["necessity"], "at_least_one_row",
        "{view}"
    );
    assert!(missing[0].get("identity").is_none(), "{view}");
    assert!(missing[0]["supplier"].get("identity").is_none(), "{view}");
    assert!(missing[0]["line"].get("row").is_none(), "{view}");
}

/// The building permit of fixture B, its forms loaded and its type defined.
async fn permit_store() -> (Store, Value) {
    let fixture: Value = serde_json::from_str(PERMIT).expect("fixture B");
    let case = &fixture["cases"][0];
    let store = Store::new();
    for step in case["setup"].as_array().expect("setup") {
        store.load(step["args"]["document"].clone()).await;
    }
    store
        .define(fixture["document"]["operation_types"][0].clone())
        .await;
    (store, case["given"].clone())
}

/// The permit read with the applicant's answer to whether they own the property, the
/// application filled and the drawings issued and signed.
async fn permit_frontier(owns: Option<&str>) -> Value {
    let (store, given) = permit_store().await;
    let mut records: Vec<Value> = given["records"]
        .as_array()
        .expect("records")
        .iter()
        .filter(|record| record["field"] != OWNS)
        .cloned()
        .collect();
    if let Some(owns) = owns {
        records.push(fact(
            "owns",
            OWNS,
            json!(owns),
            Some(who("person", "applicant-1")),
        ));
    }
    store
        .frontier("building-permit", given["bindings"].clone(), records, None)
        .await
}

fn names_letter(value: &Value) -> bool {
    value.to_string().contains(LETTER)
}

#[tokio::test]
async fn the_applicant_who_owns_the_property_is_not_asked_for_the_owners_lines() {
    let view = permit_frontier(Some("yes")).await;
    assert!(!names_letter(&view["items"]), "{view}");
    assert!(of_kind(&view, "value_missing").is_empty(), "{view}");
    assert_eq!(
        view["lines_not_asked"],
        json!({"rule": 2, "optional_slot_unbound": 0, "not_this_type": 0}),
        "{view}"
    );
}

#[tokio::test]
async fn an_applicant_who_does_not_own_it_owes_the_letter_and_the_owners_name() {
    let view = permit_frontier(Some("no")).await;
    let documents: Vec<&Value> = of_kind(&view, "document_missing")
        .into_iter()
        .map(|item| &item["document_type"])
        .collect();
    assert!(documents.contains(&&json!(LETTER)), "{view}");
    let blocked = of_kind(&view, "act_blocked");
    assert!(
        blocked
            .iter()
            .any(|item| item["step"] == "submit-application"
                && names_letter(&item["documents_unmet"])),
        "{view}"
    );
    let missing = of_kind(&view, "value_missing");
    assert_eq!(missing.len(), 1, "{view}");
    assert_eq!(missing[0]["field"], "legal name", "{view}");
    assert_eq!(missing[0]["slot"], "property-owner", "{view}");
    assert_eq!(view["lines_not_asked"]["rule"], 0, "{view}");
}

#[tokio::test]
async fn with_no_answer_the_owners_lines_are_not_asked() {
    let view = permit_frontier(None).await;
    assert!(!names_letter(&view["items"]), "{view}");
    assert_eq!(
        fields_missing(&view),
        [(OWNS.to_owned(), Value::Null)],
        "{view}"
    );
    assert_eq!(view["lines_not_asked"]["rule"], 2, "{view}");
}

#[tokio::test]
async fn forms_check_lists_the_letter_as_asked_only_on_no() {
    let (store, _) = permit_store().await;
    for (answer, asked) in [("no", true), ("yes", false)] {
        let reply = store
            .call(
                "forms.check",
                json!({"forms": ["BP-1"], "answers": [{"subject": "applicant", "field": OWNS, "value": answer}]}),
                true,
            )
            .await;
        let letter: Vec<&Value> = reply["requiring"]
            .as_array()
            .expect("requiring")
            .iter()
            .filter(|row| row["document_type"] == LETTER)
            .collect();
        assert_eq!(letter.len(), 1, "{reply}");
        assert_eq!(letter[0]["asked"], asked, "{answer}: {reply}");
        assert_eq!(letter[0]["form"], "BP-1", "{reply}");
        let empty = |key: &str| reply[key].as_array().is_some_and(Vec::is_empty);
        let consistent = [
            "findings",
            "unresolved_answers",
            "unplaced_answers",
            "answers_not_asked",
            "rules_unchecked",
            "constraints_unchecked",
        ]
        .iter()
        .all(|key| empty(key));
        assert_eq!(reply["consistent"], consistent, "{answer}: {reply}");
    }
}

/// An answer outside the field's values fills no line: forms.check reports it beside a
/// `missing` finding on the line it was asked on, and the frontier still owes the value.
#[tokio::test]
async fn an_answer_outside_the_fields_values_leaves_its_line_owed() {
    let (store, _) = permit_store().await;
    let reply = store
        .call(
            "forms.check",
            json!({"forms": ["BP-1"], "answers": [{"subject": "applicant", "field": OWNS, "value": "maybe"}]}),
            true,
        )
        .await;
    let findings = reply["findings"].as_array().expect("findings");
    let outside: Vec<&Value> = findings
        .iter()
        .filter(|finding| finding["kind"] == "value_outside_domain")
        .collect();
    assert_eq!(outside.len(), 1, "{reply}");
    assert_eq!(outside[0]["field"], OWNS, "{reply}");
    assert_eq!(outside[0]["allowed"], json!(["yes", "no"]), "{reply}");
    let line = &outside[0]["asked_on"][0]["item_id"];
    assert!(
        findings.iter().any(|finding| finding["kind"] == "missing"
            && finding["field"] == OWNS
            && finding["lines"]
                .as_array()
                .is_some_and(|lines| lines.iter().any(|printed| printed["id"] == *line))),
        "{reply}"
    );
    assert_eq!(reply["consistent"], false, "{reply}");

    let view = permit_frontier(Some("maybe")).await;
    assert!(!names_letter(&view["items"]), "{view}");
    assert_eq!(
        fields_missing(&view),
        [(OWNS.to_owned(), Value::Null)],
        "{view}"
    );
    assert_eq!(view["lines_not_asked"]["rule"], 2, "{view}");
}

const LETTER_LABEL: &str = "Letter of authority from the owner";

/// Puts the letter of authority about `about` and adds a second line of the same label and
/// document type about `twin`. With `group`, the two lines are the members of one `one_of`
/// group of that name.
fn twin_letters(value: &mut Value, about: &str, twin: &str, group: Option<&str>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Array(items)) = map.get_mut("items") {
                if let Some(at) = items.iter().position(|item| item["label"] == LETTER_LABEL) {
                    items[at]["about"] = json!(about);
                    if let Some(group) = group {
                        items[at]["necessity"] = json!("one_of");
                        items[at]["group"] = json!(group);
                    }
                    let mut copy = items[at].clone();
                    copy["order"] = json!(6);
                    copy["about"] = json!(twin);
                    items.push(copy);
                    return;
                }
            }
            for value in map.values_mut() {
                twin_letters(value, about, twin, group);
            }
        }
        Value::Array(list) => {
            for value in list {
                twin_letters(value, about, twin, group);
            }
        }
        _ => {}
    }
}

/// Fixture B with two letter lines of one label, one about the property owner and one about
/// the applicant, loaded and defined. With `undecided`, the form's property owner takes a role
/// no slot of the type takes, so that subject resolves to no slot.
async fn twin_letter_store(undecided: bool) -> (Store, Value) {
    twin_letter_store_with(undecided, "applicant", None).await
}

/// As [`twin_letter_store`], with the second letter line about `twin`, and the two letter lines
/// one `one_of` group when `group` names one.
async fn twin_letter_store_with(
    undecided: bool,
    twin: &str,
    group: Option<&str>,
) -> (Store, Value) {
    let fixture: Value = serde_json::from_str(PERMIT).expect("fixture B");
    let case = &fixture["cases"][0];
    let store = Store::new();
    for step in case["setup"].as_array().expect("setup") {
        let mut document = step["args"]["document"].clone();
        twin_letters(&mut document, "property-owner", twin, group);
        if undecided && document["form_id"] == "BP-1" {
            for subject in document["subjects"].as_array_mut().expect("subjects") {
                if subject["id"] == "property-owner" {
                    subject["role"] = json!("holder");
                }
            }
        }
        store.load(document).await;
    }
    store
        .define(fixture["document"]["operation_types"][0].clone())
        .await;
    (store, case["given"].clone())
}

/// The twin-letter permit read for an applicant who does not own the property.
async fn twin_letter_frontier(undecided: bool) -> Value {
    let (store, given) = twin_letter_store(undecided).await;
    let mut records: Vec<Value> = given["records"]
        .as_array()
        .expect("records")
        .iter()
        .filter(|record| record["field"] != OWNS)
        .cloned()
        .collect();
    records.push(fact(
        "owns",
        OWNS,
        json!("no"),
        Some(who("person", "applicant-1")),
    ));
    store
        .frontier("building-permit", given["bindings"].clone(), records, None)
        .await
}

/// How many `document_missing` items name the letter, and whether the submission waits on it.
fn letter_owed(view: &Value) -> (usize, bool) {
    let owed = of_kind(view, "document_missing")
        .iter()
        .filter(|item| item["document_type"] == LETTER)
        .count();
    let held = of_kind(view, "act_blocked")
        .iter()
        .any(|item| item["step"] == "submit-application" && names_letter(&item["documents_unmet"]));
    (owed, held)
}

#[tokio::test]
async fn forms_check_names_each_requiring_line_and_its_subject() {
    let (store, _) = twin_letter_store(false).await;
    let reply = store
        .call(
            "forms.check",
            json!({"forms": ["BP-1"], "answers": [{"subject": "applicant", "field": OWNS, "value": "no"}]}),
            true,
        )
        .await;
    let letters: Vec<&Value> = reply["requiring"]
        .as_array()
        .expect("requiring")
        .iter()
        .filter(|row| row["document_type"] == LETTER)
        .collect();
    assert_eq!(letters.len(), 2, "{reply}");
    assert!(
        letters.iter().all(|row| row["item"] == LETTER_LABEL),
        "{reply}"
    );
    assert_ne!(letters[0]["line"], letters[1]["line"], "{reply}");
    assert!(letters.iter().all(|row| row["line"].is_string()), "{reply}");
    let mut subjects: Vec<&Value> = letters.iter().map(|row| &row["about"]).collect();
    subjects.sort_by_key(|subject| subject.to_string());
    assert_eq!(
        subjects,
        [&json!("applicant"), &json!("property-owner")],
        "{reply}"
    );
}

/// Two requiring lines of one revision share a label and a document type and differ by
/// subject. With both subjects resolved and bound, each line gives its own `document_missing`
/// (A8.3).
#[tokio::test]
async fn lines_sharing_a_label_each_give_their_own_document_missing() {
    let view = twin_letter_frontier(false).await;
    assert_eq!(letter_owed(&view), (2, true), "{view}");
    assert_eq!(view["lines_waiting"]["subject_unresolved"], 0, "{view}");
}

/// Leaving out the line whose subject resolves to no slot (A12.4) leaves the line that shares
/// its label owed, and the left-out line is counted on its own.
#[tokio::test]
async fn a_line_sharing_a_label_with_a_left_out_line_is_still_owed() {
    // Read several times: the lines' order on the way through the frontier must not decide
    // which one is left out.
    for _ in 0..8 {
        let view = twin_letter_frontier(true).await;
        assert_eq!(letter_owed(&view), (1, true), "{view}");
        // The property owner's letter and its legal name line.
        assert_eq!(view["lines_waiting"]["subject_unresolved"], 2, "{view}");
    }
}

/// Decides the form's property owner with `decision` (`not_this_type`, or a slot) and checks
/// that the decision is the one kept.
async fn decide_owner(store: &Store, decision: Value) {
    let mut params = json!({"type": "building-permit", "form": "BP-1",
        "subjects": ["property-owner"], "reason": "read against the form's signature page"});
    for (key, value) in decision.as_object().expect("decision") {
        params[key] = value.clone();
    }
    let decided = store.call("operation.decide", params, true).await;
    for (key, value) in decision.as_object().expect("decision") {
        assert_eq!(decided["decision"][key], *value, "{decided}");
    }
}

/// The permit of `store` read for an applicant who does not own the property.
async fn not_owner_frontier(store: &Store, given: &Value) -> Value {
    let mut records: Vec<Value> = given["records"]
        .as_array()
        .expect("records")
        .iter()
        .filter(|record| record["field"] != OWNS)
        .cloned()
        .collect();
    records.push(fact(
        "owns",
        OWNS,
        json!("no"),
        Some(who("person", "applicant-1")),
    ));
    store
        .frontier("building-permit", given["bindings"].clone(), records, None)
        .await
}

/// A subject decided `not_this_type` is decided: its lines are not asked and wait on nothing
/// (A42).
#[tokio::test]
async fn a_subject_decided_not_this_type_leaves_no_line_waiting() {
    let (store, given) = twin_letter_store(true).await;
    decide_owner(&store, json!({"not_this_type": true})).await;
    let view = not_owner_frontier(&store, &given).await;
    assert_eq!(letter_owed(&view), (1, true), "{view}");
    assert_eq!(view["lines_waiting"]["subject_unresolved"], 0, "{view}");
    // The property owner's letter and its legal name line.
    assert_eq!(view["lines_not_asked"]["not_this_type"], 2, "{view}");
}

/// A later decision naming the subject with a slot replaces a `not_this_type` one: its lines
/// leave `lines_not_asked` and are owed again.
#[tokio::test]
async fn a_later_slot_decision_moves_the_lines_out_of_not_this_type() {
    let (store, given) = twin_letter_store(true).await;
    decide_owner(&store, json!({"not_this_type": true})).await;
    decide_owner(&store, json!({"slot": "property-owner"})).await;
    let view = not_owner_frontier(&store, &given).await;
    assert_eq!(letter_owed(&view), (2, true), "{view}");
    assert_eq!(view["lines_not_asked"]["not_this_type"], 0, "{view}");
    assert_eq!(view["lines_waiting"]["subject_unresolved"], 0, "{view}");
}

/// A member of a `one_of` group whose subject is decided `not_this_type` is no member of the
/// group: the group is owed through the member left, and nothing waits (A42).
#[tokio::test]
async fn a_one_of_member_decided_not_this_type_does_not_make_its_group_wait() {
    let (store, given) = twin_letter_store_with(true, "applicant", Some("authority")).await;
    decide_owner(&store, json!({"not_this_type": true})).await;
    let view = not_owner_frontier(&store, &given).await;
    assert_eq!(letter_owed(&view), (1, true), "{view}");
    assert_eq!(view["lines_waiting"]["subject_unresolved"], 0, "{view}");
    assert_eq!(view["lines_not_asked"]["not_this_type"], 2, "{view}");
}

/// A `one_of` group whose every member is about a subject decided `not_this_type` does not
/// wait and gives no `document_missing` (A42).
#[tokio::test]
async fn a_one_of_group_wholly_not_this_type_neither_waits_nor_is_owed() {
    let (store, given) = twin_letter_store_with(true, "property-owner", Some("authority")).await;
    decide_owner(&store, json!({"not_this_type": true})).await;
    let view = not_owner_frontier(&store, &given).await;
    assert_eq!(letter_owed(&view), (0, false), "{view}");
    assert_eq!(view["lines_waiting"]["subject_unresolved"], 0, "{view}");
    // Both letter lines and the owner's legal name line.
    assert_eq!(view["lines_not_asked"]["not_this_type"], 3, "{view}");
}
