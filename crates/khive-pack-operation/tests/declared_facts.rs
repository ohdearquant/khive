//! Declared fact fields (ADR-222 Amendment 4), run against an in-memory store.
//!
//! The fixture is a permit: a clerk searches the lien register and issues, and notifies the
//! office once the office's legal name is known. The type declares the facts it takes, so a
//! misspelt field or a value of another JSON type is refused at `record`.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "permit-types";
const CLERK: &str = "clerk-1";
const OFFICE: &str = "office-1";
const LIEN: &str = "lien status";
const CASE: &str = "case number";
const NAME: &str = "legal name";
const FEE: &str = "fee amount";
const FLAGS: &str = "flags";
const APPROVED: &str = "approved";
const CONDITIONS: &str = "conditions";

const D1: &str = "2030-01-01T09:00:00Z";
const D2: &str = "2030-01-02T09:00:00Z";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

#[derive(Clone)]
struct Caller {
    identity: RequestIdentity,
    explicit: Option<&'static str>,
}

fn who(actor: &str, explicit: Option<&'static str>, visible: &[&str]) -> Caller {
    Caller {
        identity: RequestIdentity {
            namespace: explicit.unwrap_or("local").to_owned(),
            actor_id: Some(actor.to_owned()),
            visible_namespaces: visible.iter().map(|ns| (*ns).to_owned()).collect(),
            ..Default::default()
        },
        explicit,
    }
}

fn author() -> Caller {
    who("type-author", Some(TYPES), &[])
}

fn office() -> Caller {
    who(CLERK, None, &[TYPES])
}

fn with_namespace(caller: &Caller, mut params: Value) -> Value {
    if let (Some(namespace), Value::Object(map)) = (caller.explicit, &mut params) {
        map.insert("namespace".to_owned(), json!(namespace));
    }
    params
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
            actor_id: Some(CLERK.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(CLERK.to_owned()));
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
        store.load_fields().await;
        store
    }

    async fn call(&self, caller: Caller, verb: &str, params: Value) -> Value {
        let params = with_namespace(&caller, params);
        self.registry
            .dispatch_with_identity(verb, params.clone(), Some(caller.identity))
            .await
            .unwrap_or_else(|e| panic!("{verb} {params}: {e}"))
    }

    async fn refused(&self, caller: Caller, verb: &str, params: Value) -> String {
        let params = with_namespace(&caller, params);
        match self
            .registry
            .dispatch_with_identity(verb, params.clone(), Some(caller.identity))
            .await
        {
            Ok(reply) => panic!("{verb} {params} was accepted: {reply}"),
            Err(error) => error.to_string(),
        }
    }

    /// Loads the fields the types read, in the type namespace.
    async fn load_fields(&self) {
        let fields = [
            (LIEN, "text"),
            (CASE, "identifier"),
            (NAME, "text"),
            (FEE, "amount"),
            (FLAGS, "text"),
            (APPROVED, "boolean"),
            (CONDITIONS, "list"),
        ];
        let items: Vec<Value> = fields
            .iter()
            .enumerate()
            .map(|(i, (name, _))| {
                json!({"label": name, "page": 1, "order": i + 1, "item_kind": "text",
                    "filled_by": "clerk", "about": "clerk", "field": name})
            })
            .collect();
        let definitions: Vec<Value> = fields
            .iter()
            .map(|(name, value_type)| {
                json!({"name": name, "definition": format!("The {name} of a permit."), "value_type": value_type})
            })
            .collect();
        let loaded = self
            .call(
                author(),
                "forms.load",
                json!({"document": {
                    "form_id": "PERMIT-2",
                    "revision": "2030-01",
                    "title": "Form PERMIT-2",
                    "source": {"url": "https://forms.example/PERMIT-2.pdf", "sha256": "8".repeat(64)},
                    "terms": {"kinds": ["person"], "roles": ["clerk"]},
                    "subjects": [{"id": "clerk", "kind": "person", "role": "clerk"}],
                    "fields": definitions,
                    "items": items,
                }}),
            )
            .await;
        assert_eq!(loaded["loaded"], true, "{loaded}");
    }

    async fn define(&self, document: Value) -> Value {
        self.call(
            author(),
            "operation.define",
            json!({ "document": document }),
        )
        .await
    }

    async fn define_refused(&self, document: Value) -> String {
        self.refused(
            author(),
            "operation.define",
            json!({ "document": document }),
        )
        .await
    }

    async fn open(&self, type_id: &str, bindings: Value) -> String {
        let opened = self
            .call(
                office(),
                "operation.open",
                json!({"type": type_id, "bindings": bindings}),
            )
            .await;
        opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    }

    /// The permit type defined with `facts` (left out when `None`), and one operation opened.
    async fn permit(&self, facts: Option<Value>) -> String {
        self.define(json!({"operation_types": [permit_type(facts)]}))
            .await;
        self.open(
            "permit",
            json!({
                "applicant": [person("a1"), person("a2")],
                "clerk": person(CLERK),
                "office": person(OFFICE),
            }),
        )
        .await
    }

    async fn record(&self, operation: &str, items: Value) -> Value {
        self.call(
            office(),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await
    }

    async fn record_refused(&self, operation: &str, items: Value) -> String {
        self.refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await
    }

    async fn frontier(&self, operation: &str, as_of: &str) -> Value {
        self.call(
            office(),
            "operation.frontier",
            json!({"operation": operation, "as_of": as_of}),
        )
        .await
    }
}

fn permit_type(facts: Option<Value>) -> Value {
    let mut type_ = json!({
        "id": "permit",
        "version": 1,
        "slots": [{"name": "applicant", "repeats": true}, {"name": "clerk"}, {"name": "office"}],
        "requirements": [
            {"name": "lien-clear", "level": "soft", "resolved_by": "clerk",
             "holds": [{"fact": {"field": LIEN, "equals": "clear"}}]}
        ],
        "steps": [
            {"name": "search", "by": "clerk", "produces": [{"field": LIEN, "class": "read"}]},
            {"name": "notify", "by": "clerk",
             "activated_by": [[{"fact": {"field": NAME, "slot": "office", "present": true}}]]},
            {"name": "issue", "by": "clerk", "after": ["search"], "outcome": true}
        ]
    });
    if let Some(facts) = facts {
        type_["facts"] = facts;
    }
    type_
}

/// The facts the permit type reads and writes, and the case number per applicant.
fn declared() -> Value {
    json!([
        {"field": LIEN, "json_type": "string"},
        {"field": CASE, "slot": "applicant", "json_type": "string"},
        {"field": NAME, "slot": "office", "json_type": "string"},
        {"field": NAME, "slot": "applicant", "json_type": "string"}
    ])
}

fn person(key: &str) -> Value {
    json!({"kind": "person", "key": key})
}

fn fact(key: &str, field: &str, value: Value, identity: Option<&str>) -> Value {
    let mut item =
        json!({"kind": "fact", "key": key, "field": field, "value": value, "observed_at": D1});
    if let Some(identity) = identity {
        item["identity"] = person(identity);
    }
    item
}

fn binding(key: &str, slot: &str, identity: &str) -> Value {
    json!({"kind": "binding", "key": key, "slot": slot, "identity": person(identity)})
}

fn step_status(frontier: &Value, step: &str) -> Value {
    frontier["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|row| row["step"] == step)
        .unwrap_or_else(|| panic!("step {step} in {frontier}"))["status"]
        .clone()
}

fn replayed(reply: &Value) -> Vec<bool> {
    reply["recorded"]
        .as_array()
        .unwrap_or_else(|| panic!("recorded: {reply}"))
        .iter()
        .map(|row| row["replayed"].as_bool().expect("replayed"))
        .collect()
}

#[tokio::test]
async fn a_type_without_facts_takes_a_fact_about_any_field() {
    let store = Store::new().await;
    let operation = store.permit(None).await;
    let reply = store
        .record(
            &operation,
            json!([fact("any-1", "a field nobody loaded", json!(1), None)]),
        )
        .await;
    assert_eq!(replayed(&reply), vec![false], "{reply}");
}

#[tokio::test]
async fn a_fact_about_an_undeclared_field_is_refused_and_nothing_of_the_call_is_written() {
    let store = Store::new().await;
    let operation = store.permit(Some(declared())).await;
    let refused = store
        .record_refused(
            &operation,
            json!([
                fact("lien-1", LIEN, json!("clear"), None),
                fact("typo-1", "lein status", json!("clear"), None)
            ]),
        )
        .await;
    assert!(refused.contains("unknown_fact_field"), "{refused}");
    assert!(
        refused.contains("permit declares no fact lein status"),
        "{refused}"
    );
    // The call's earlier item was not written: recording it now is a first write.
    let reply = store
        .record(
            &operation,
            json!([fact("lien-1", LIEN, json!("clear"), None)]),
        )
        .await;
    assert_eq!(replayed(&reply), vec![false], "{reply}");
}

#[tokio::test]
async fn a_fact_about_a_slot_is_taken_for_an_identity_bound_there_and_refused_otherwise() {
    let store = Store::new().await;
    let operation = store.permit(Some(declared())).await;
    let taken = store
        .record(
            &operation,
            json!([fact("case-a1", CASE, json!("C-1"), Some("a1"))]),
        )
        .await;
    assert_eq!(replayed(&taken), vec![false], "{taken}");

    // An identity bound by an earlier item of the same call counts.
    let same_call = store
        .record(
            &operation,
            json!([
                binding("bind-a3", "applicant", "a3"),
                fact("case-a3", CASE, json!("C-3"), Some("a3"))
            ]),
        )
        .await;
    assert_eq!(replayed(&same_call), vec![false, false], "{same_call}");

    // The clerk is bound, but only to a slot the field is not declared about.
    let other_slot = store
        .record_refused(
            &operation,
            json!([fact("case-clerk", CASE, json!("C-9"), Some(CLERK))]),
        )
        .await;
    assert!(other_slot.contains("unknown_fact_field"), "{other_slot}");
    assert!(
        other_slot.contains("person:clerk-1 is not bound to a slot permit declares case number about; it declares it about slot applicant"),
        "{other_slot}"
    );

    // A fact with no identity is about the operation, which the field is not declared about.
    let no_identity = store
        .record_refused(
            &operation,
            json!([fact("case-op", CASE, json!("C-0"), None)]),
        )
        .await;
    assert!(no_identity.contains("unknown_fact_field"), "{no_identity}");
    assert!(
        no_identity.contains("declares case number only about slot applicant"),
        "{no_identity}"
    );
}

#[tokio::test]
async fn each_json_type_is_taken_with_a_matching_value_and_refused_with_another() {
    let store = Store::new().await;
    // The JSON types are not the forms value types: case number is an identifier field held
    // here as a boolean, and nothing compares the two.
    store
        .define(json!({"operation_types": [{
            "id": "typed",
            "version": 1,
            "slots": [{"name": "clerk"}],
            "steps": [{"name": "issue", "by": "clerk", "outcome": true}],
            "facts": [
                {"field": LIEN, "json_type": "string"},
                {"field": FEE, "json_type": "number"},
                {"field": CASE, "json_type": "boolean"},
                {"field": NAME, "json_type": "object"},
                {"field": FLAGS, "json_type": "array"}
            ]
        }]}))
        .await;
    let operation = store.open("typed", json!({"clerk": person(CLERK)})).await;
    let cases = [
        (LIEN, json!("clear"), json!(1), "string", "number"),
        (FEE, json!(12), json!("12"), "number", "string"),
        (CASE, json!(true), json!("yes"), "boolean", "string"),
        (
            NAME,
            json!({"given": "Ada"}),
            json!(["Ada"]),
            "object",
            "array",
        ),
        (
            FLAGS,
            json!(["rush"]),
            json!({"rush": true}),
            "array",
            "object",
        ),
    ];
    for (index, (field, good, bad, declared, given)) in cases.into_iter().enumerate() {
        let reply = store
            .record(
                &operation,
                json!([fact(&format!("good-{index}"), field, good, None)]),
            )
            .await;
        assert_eq!(replayed(&reply), vec![false], "{field}: {reply}");
        let refused = store
            .record_refused(
                &operation,
                json!([fact(&format!("bad-{index}"), field, bad, None)]),
            )
            .await;
        assert!(
            refused.contains("fact_json_type_mismatch"),
            "{field}: {refused}"
        );
        assert!(
            refused.contains(&format!(
                "{field} about the operation is declared as {declared}, but the value given is {given}"
            )),
            "{field}: {refused}"
        );
    }
    let fraction = store
        .record(
            &operation,
            json!([fact("fee-fraction", FEE, json!(12.5), None)]),
        )
        .await;
    assert_eq!(replayed(&fraction), vec![false], "{fraction}");
    let null = store
        .record_refused(
            &operation,
            json!([fact("lien-null", LIEN, Value::Null, None)]),
        )
        .await;
    assert!(null.contains("fact_json_type_mismatch"), "{null}");
    assert!(null.contains("the value given is null"), "{null}");
}

#[tokio::test]
async fn boolean_and_list_fields_match_step_requirements_and_declared_facts() {
    let store = Store::new().await;
    let document = |field: &str, value_type: &str, json_type: &str| {
        json!({"operation_types": [{
            "id": "typed-carrier",
            "version": 1,
            "slots": [{"name": "clerk"}],
            "steps": [{"name": "issue", "by": "clerk", "outcome": true,
                "requires": [{"field": field, "value_type": value_type}]}],
            "facts": [{"field": field, "json_type": json_type}]
        }]})
    };

    for (field, required, held, json_type) in [
        (LIEN, "boolean", "text", "boolean"),
        (APPROVED, "text", "boolean", "boolean"),
        (CONDITIONS, "boolean", "list", "array"),
    ] {
        let refused = store
            .define_refused(document(field, required, json_type))
            .await;
        assert!(refused.contains("value_type_mismatch"), "{refused}");
        assert!(
            refused.contains(&format!(
                "requires {field} as {required}, but the field holds {held}"
            )),
            "{refused}"
        );
    }

    store
        .define(json!({"operation_types": [{
            "id": "typed-carrier",
            "version": 1,
            "slots": [{"name": "clerk"}],
            "steps": [{"name": "issue", "by": "clerk", "outcome": true,
                "requires": [
                    {"field": APPROVED, "value_type": "boolean"},
                    {"field": CONDITIONS, "value_type": "list"}
                ]}],
            "facts": [
                {"field": APPROVED, "json_type": "boolean"},
                {"field": CONDITIONS, "json_type": "array"}
            ]
        }]}))
        .await;
    let operation = store
        .open("typed-carrier", json!({"clerk": person(CLERK)}))
        .await;
    let before = store.frontier(&operation, D2).await;
    let missing: Vec<_> = before["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["kind"] == "input_missing")
        .collect();
    assert_eq!(missing.len(), 2, "{before}");
    for (field, value_type) in [(APPROVED, "boolean"), (CONDITIONS, "list")] {
        assert!(
            missing
                .iter()
                .any(|item| item["field"] == field && item["value_type"] == value_type),
            "{before}"
        );
    }
    let reply = store
        .record(
            &operation,
            json!([
                fact("approved", APPROVED, json!(false), None),
                fact("conditions", CONDITIONS, json!([]), None)
            ]),
        )
        .await;
    assert_eq!(replayed(&reply), vec![false, false], "{reply}");
    let after = store.frontier(&operation, D2).await;
    assert!(
        after["items"]
            .as_array()
            .expect("items")
            .iter()
            .all(|item| item["kind"] != "input_missing"),
        "{after}"
    );

    for (field, value) in [(APPROVED, json!("false")), (CONDITIONS, json!({}))] {
        let refused = store
            .record_refused(&operation, json!([fact("wrong", field, value, None)]))
            .await;
        assert!(refused.contains("fact_json_type_mismatch"), "{refused}");
    }
}

#[tokio::test]
async fn define_refuses_an_undeclared_read_and_a_malformed_list() {
    let store = Store::new().await;
    let without = |drop: &str, slot: Option<&str>| {
        let mut facts = declared();
        facts
            .as_array_mut()
            .expect("list")
            .retain(|fact| !(fact["field"] == drop && fact["slot"].as_str() == slot));
        json!({"operation_types": [permit_type(Some(facts))]})
    };
    let with = |extra: Value| {
        let mut facts = declared();
        facts.as_array_mut().expect("list").push(extra);
        json!({"operation_types": [permit_type(Some(facts))]})
    };
    let mut pinned = permit_type(Some(declared()));
    pinned["steps"]
        .as_array_mut()
        .expect("steps")
        .push(json!({"name": "check", "step_type": {"id": "case-check", "version": 1}}));
    let pinned = json!({
        "step_types": [{"id": "case-check", "version": 1, "by": "clerk",
                        "requires": [{"field": CASE, "value_type": "identifier"}]}],
        "operation_types": [pinned]
    });
    let cases = [
        (
            without(NAME, Some("office")),
            "unknown_fact_field",
            "a rule on step notify reads legal name about slot office, which facts does not declare",
        ),
        (
            without(LIEN, None),
            "unknown_fact_field",
            "requirement lien-clear reads lien status about the operation",
        ),
        (
            pinned,
            "unknown_fact_field",
            "step check (step type case-check v1) requires case number about the operation",
        ),
        (
            json!({"operation_types": [permit_type(Some(json!([])))]}),
            "invalid_document",
            "facts is empty",
        ),
        (
            with(json!({"field": LIEN, "json_type": "number"})),
            "duplicate_fact",
            "facts declares lien status about the operation twice",
        ),
        (
            with(json!({"field": FEE, "slot": "nobody", "json_type": "number"})),
            "unknown_slot",
            "about slot nobody, which the type does not declare",
        ),
        (
            with(json!({"field": "fax number", "json_type": "string"})),
            "unknown_field",
            "fax number",
        ),
    ];
    for (document, code, text) in cases {
        let refused = store.define_refused(document).await;
        assert!(refused.contains(code), "{code}: {refused}");
        assert!(refused.contains(text), "{code}: {refused}");
    }
}

#[tokio::test]
async fn a_type_defined_without_facts_keeps_its_bytes_and_one_with_facts_does_not_share_them() {
    let store = Store::new().await;
    let first = store
        .define(json!({"operation_types": [permit_type(None)]}))
        .await;
    let again = store
        .define(json!({"operation_types": [permit_type(None)]}))
        .await;
    assert_eq!(
        again["already_published"][0]["digest"], first["published"][0]["digest"],
        "{again}"
    );
    let mut declaring = permit_type(Some(declared()));
    declaring["version"] = json!(2);
    let mut plain = permit_type(None);
    plain["version"] = json!(3);
    let declaring = store.define(json!({"operation_types": [declaring]})).await;
    let plain = store.define(json!({"operation_types": [plain]})).await;
    assert_ne!(
        declaring["published"][0]["digest"], plain["published"][0]["digest"],
        "the declared list is in the bytes"
    );
}

/// A term on a slot that holds one identity reads the identity bound there (ADR-222 A4.4):
/// the office's legal name activates the notice, an applicant's does not.
#[tokio::test]
async fn a_term_on_a_one_identity_slot_reads_the_identity_bound_there() {
    let store = Store::new().await;
    let operation = store.permit(Some(declared())).await;
    store
        .record(
            &operation,
            json!([fact("name-a1", NAME, json!("Ada"), Some("a1"))]),
        )
        .await;
    let before = store.frontier(&operation, D2).await;
    assert_ne!(step_status(&before, "notify"), "owed", "{before}");
    store
        .record(
            &operation,
            json!([fact("name-office", NAME, json!("Registry"), Some(OFFICE))]),
        )
        .await;
    let after = store.frontier(&operation, D2).await;
    assert_eq!(step_status(&after, "notify"), "owed", "{after}");
}

/// An identity bound to two slots that declare one field with different JSON types takes no
/// value for it, because the value must match each declared type (ADR-222 A4.2).
#[tokio::test]
async fn an_identity_bound_to_two_slots_must_match_each_declared_json_type() {
    let store = Store::new().await;
    let operation = store
        .permit(Some(json!([
            {"field": LIEN, "json_type": "string"},
            {"field": NAME, "slot": "office", "json_type": "string"},
            {"field": NAME, "slot": "applicant", "json_type": "object"}
        ])))
        .await;
    // Each slot alone takes its own type.
    let office_only = store
        .record(
            &operation,
            json!([fact("name-office", NAME, json!("Registry"), Some(OFFICE))]),
        )
        .await;
    assert_eq!(replayed(&office_only), vec![false], "{office_only}");
    let applicant_only = store
        .record(
            &operation,
            json!([fact("name-a1", NAME, json!({"given": "Ada"}), Some("a1"))]),
        )
        .await;
    assert_eq!(replayed(&applicant_only), vec![false], "{applicant_only}");

    // The office is also bound as an applicant, so both entries apply to it.
    let bound = store
        .record(
            &operation,
            json!([binding("bind-office-applicant", "applicant", OFFICE)]),
        )
        .await;
    assert_eq!(replayed(&bound), vec![false], "{bound}");
    let as_string = store
        .record_refused(
            &operation,
            json!([
                fact("lien-both", LIEN, json!("clear"), None),
                fact("name-both-string", NAME, json!("Registry"), Some(OFFICE))
            ]),
        )
        .await;
    assert!(as_string.contains("fact_json_type_mismatch"), "{as_string}");
    assert!(
        as_string.contains(
            "legal name about slot applicant is declared as object, but the value given is string"
        ),
        "{as_string}"
    );
    let as_object = store
        .record_refused(
            &operation,
            json!([fact(
                "name-both-object",
                NAME,
                json!({"given": "Registry"}),
                Some(OFFICE)
            )]),
        )
        .await;
    assert!(as_object.contains("fact_json_type_mismatch"), "{as_object}");
    assert!(
        as_object.contains(
            "legal name about slot office is declared as string, but the value given is object"
        ),
        "{as_object}"
    );
    // The refused call's earlier item was not written: recording it now is a first write.
    let reply = store
        .record(
            &operation,
            json!([fact("lien-both", LIEN, json!("clear"), None)]),
        )
        .await;
    assert_eq!(replayed(&reply), vec![false], "{reply}");
}

#[tokio::test]
async fn a_field_declared_in_another_spelling_is_taken_in_its_canonical_spelling() {
    let store = Store::new().await;
    // The declaration and the requirement's term name one field in two spellings, and the type
    // is defined: define writes the canonical name in both.
    let operation = store
        .permit(Some(json!([
            {"field": "Lien  Status", "json_type": "string"},
            {"field": NAME, "slot": "office", "json_type": "string"}
        ])))
        .await;
    let refused = store
        .record_refused(
            &operation,
            json!([fact(
                "lien-as-written",
                "Lien  Status",
                json!("clear"),
                None
            )]),
        )
        .await;
    assert!(refused.contains("unknown_fact_field"), "{refused}");
    assert!(
        refused.contains("permit declares no fact Lien  Status; the declared field is lien status"),
        "{refused}"
    );
    let reply = store
        .record(
            &operation,
            json!([fact("lien-canonical", LIEN, json!("clear"), None)]),
        )
        .await;
    assert_eq!(replayed(&reply), vec![false], "{reply}");
}
