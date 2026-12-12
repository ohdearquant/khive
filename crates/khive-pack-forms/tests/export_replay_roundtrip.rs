//! Export and replay round-trip for a form using subjects, per-item state,
//! repeating subjects and items, subject selection, and cross-line constraints,
//! run against in-memory stores with the kg and forms packs installed.

use std::collections::HashMap;

use khive_pack_forms::FormsPack;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_kg as _;

const FORM_ID: &str = "RT-1";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

impl Store {
    fn new() -> Self {
        let packs = vec!["kg".to_owned(), FormsPack::NAME.to_owned()];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("forms-reader".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("forms-reader".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("kg and forms are discovered through their factories");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            _runtime: runtime,
        }
    }

    async fn call(&self, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch(verb, params.clone())
            .await
            .unwrap_or_else(|e| panic!("{verb} {params}: {e}"))
    }

    async fn load(&self, document: Value) -> Value {
        let reply = self.call("forms.load", json!({"document": document})).await;
        assert_eq!(reply["loaded"], true, "{reply}");
        reply
    }

    async fn export(&self) -> Value {
        self.call("forms.export", json!({})).await
    }

    async fn replay(&self, document: Value) -> Value {
        let reply = self
            .call("forms.replay", json!({"document": document}))
            .await;
        assert_eq!(reply["replayed"], true, "{reply}");
        reply
    }

    async fn check(&self, forms: &[&str], answers: Value) -> Value {
        self.call("forms.check", json!({"forms": forms, "answers": answers}))
            .await
    }
}

fn source(n: u8) -> Value {
    json!({
        "url": format!("https://forms.example/roundtrip-{n}.pdf"),
        "sha256": n.to_string().repeat(64)
    })
}

fn line(label: &str, order: u32, about: &str, field: &str) -> Value {
    json!({
        "label": label,
        "page": 1,
        "order": order,
        "item_kind": "text",
        "filled_by": about,
        "about": about,
        "field": field,
    })
}

/// One form revision combining subjects (with qualifiers, relations, and a
/// rule-activated subject), per-item state, subject-level and item-level
/// repeats, subject selection, necessities, known_to, and cross-line
/// constraints across folded, digits, and key comparisons.
fn roundtrip_form() -> Value {
    let by_owner = |label: &str, order: u32, about: &str, field: &str| {
        let mut item = line(label, order, about, field);
        item["filled_by"] = json!("owner");
        item
    };

    let mut holder_on_record = by_owner("Holder name on record", 2, "receiver", "holder name");
    holder_on_record["known_to"] = json!("receiver");

    let mut former_name = line("Former name", 3, "owner", "legal name");
    former_name["state"] = json!("former");
    let mut new_name = line("New name", 4, "owner", "legal name");
    new_name["state"] = json!("new");

    let mut reference_given = line("Reference code", 5, "owner", "reference code");
    reference_given["state"] = json!("given");
    let mut reference_repeated = line("Reference code again", 6, "owner", "reference code");
    reference_repeated["state"] = json!("repeated");

    let mut holding_id = by_owner(
        "Holding identifier",
        11,
        "holdings",
        "identification number",
    );
    holding_id["known_to"] = json!({"relation": "held at"});

    let mut contact_code = line("Contact code", 12, "owner", "contact code");
    contact_code["repeats"] = json!(2);
    contact_code["necessity"] = json!("at_least_one_row");

    let mut primary_beneficiary =
        line("Primary beneficiary", 13, "owner", "designated beneficiary");
    primary_beneficiary["selects"] = json!(["beneficiary one", "beneficiary two"]);

    let mut delivery = line("Delivery", 14, "owner", "delivery");
    delivery["item_kind"] = json!("choice");

    let street = by_owner("Street", 15, "postal address", "street");

    let mut phone = line("Phone", 16, "owner", "phone number");
    phone["necessity"] = json!("one_of");
    phone["group"] = json!("notice");
    let mut email = line("Email", 17, "owner", "email address");
    email["necessity"] = json!("one_of");
    email["group"] = json!("notice");

    let mut note = line("Note", 18, "owner", "note");
    note["necessity"] = json!("optional");

    json!({
        "form_id": FORM_ID,
        "revision": "2026-05",
        "title": "Asset transfer and beneficiary designation",
        "source": source(1),
        "terms": {
            "kinds": ["party", "holding", "address"],
            "roles": ["owner", "beneficiary", "holding", "receiver", "delivery address"],
            "relations": ["belongs to", "held at"],
            "purposes": [{"name": "asset transfer", "definition": "Transferring holdings between parties."}],
            "counting_qualifiers": ["first", "additional"],
            "carrying_relations": ["belongs to"]
        },
        "purposes": ["asset transfer"],
        "subjects": [
            {"id": "owner", "kind": "party", "role": "owner"},
            {"id": "beneficiary one", "kind": "party", "role": "beneficiary", "qualifier": "first"},
            {"id": "beneficiary two", "kind": "party", "role": "beneficiary", "qualifier": "additional"},
            {"id": "receiver", "kind": "party", "role": "receiver"},
            {
                "id": "holdings",
                "kind": "holding",
                "role": "holding",
                "repeats": 3,
                "relations": [
                    {"relation": "belongs to", "to": "owner"},
                    {"relation": "held at", "to": "receiver"}
                ]
            },
            {"id": "postal address", "kind": "address", "role": "delivery address"}
        ],
        "fields": [
            {"name": "holder name", "definition": "The name an account or holding is held under.", "value_type": "text", "comparison": "folded"},
            {"name": "legal name", "definition": "The name a party is registered under.", "value_type": "text"},
            {"name": "reference code", "definition": "Code identifying the transfer request.", "value_type": "identifier", "comparison": "digits"},
            {"name": "tax number", "definition": "Number a tax authority gives a party.", "value_type": "identifier", "comparison": "digits"},
            {"name": "institution", "definition": "The institution holding or receiving assets.", "value_type": "text", "comparison": "key"},
            {"name": "identification number", "definition": "Number that identifies a holding to its holder.", "value_type": "identifier"},
            {"name": "contact code", "definition": "Code a party may be verified with.", "value_type": "text"},
            {"name": "designated beneficiary", "definition": "Which listed beneficiary receives the transfer.", "value_type": "text"},
            {
                "name": "delivery",
                "definition": "How the issuer delivers what it sends back.",
                "value_type": "choice",
                "exclusive": true,
                "values": [
                    {"name": "in person", "definition": "Collected at the issuer's office."},
                    {"name": "by post", "definition": "Mailed to a postal address."}
                ]
            },
            {"name": "street", "definition": "Street and number of an address.", "value_type": "text"},
            {"name": "phone number", "definition": "A number a party is called on.", "value_type": "identifier"},
            {"name": "email address", "definition": "An address a party is mailed at.", "value_type": "text"},
            {"name": "note", "definition": "Free text added by the filer.", "value_type": "text"}
        ],
        "items": [
            line("Holder name", 1, "owner", "holder name"),
            holder_on_record,
            former_name,
            new_name,
            reference_given,
            reference_repeated,
            line("Owner's tax number", 7, "owner", "tax number"),
            by_owner("Receiver's tax number", 8, "receiver", "tax number"),
            line("Sending institution", 9, "owner", "institution"),
            by_owner("Receiving institution", 10, "receiver", "institution"),
            holding_id,
            contact_code,
            primary_beneficiary,
            delivery,
            street,
            phone,
            email,
            note
        ],
        "rules": [{
            "text": "If by post, give the postal address",
            "page": 1,
            "depends_on": [{"field": "delivery", "value": "by post"}],
            "enables": [{"subject": "postal address"}]
        }],
        "constraints": [
            {
                "must": "match",
                "text": "The name on record matches the holder's name",
                "lines": [
                    {"subject": "owner", "field": "holder name"},
                    {"subject": "receiver", "field": "holder name"}
                ]
            },
            {
                "must": "match",
                "text": "Give the reference code twice",
                "lines": [
                    {"subject": "owner", "field": "reference code", "state": "given"},
                    {"subject": "owner", "field": "reference code", "state": "repeated"}
                ]
            },
            {
                "must": "differ",
                "text": "The receiver is not the owner",
                "lines": [
                    {"subject": "owner", "field": "tax number"},
                    {"subject": "receiver", "field": "tax number"}
                ]
            },
            {
                "must": "match",
                "lines": [
                    {"subject": "owner", "field": "institution"},
                    {"subject": "receiver", "field": "institution"}
                ]
            }
        ]
    })
}

/// Complete, consistent answers covering every asked line, repeat, state,
/// selection, and constraint on the form.
fn complete_answers() -> Value {
    json!([
        {"subject": "owner", "field": "holder name", "value": "Ada Lovelace"},
        {"subject": "receiver", "field": "holder name", "value": "  ada   LOVELACE "},
        {"subject": "owner", "field": "legal name", "state": "former", "value": "Ada Byron"},
        {"subject": "owner", "field": "legal name", "state": "new", "value": "Ada Lovelace"},
        {"subject": "owner", "field": "reference code", "state": "given", "value": "12-345"},
        {"subject": "owner", "field": "reference code", "state": "repeated", "value": "12 345"},
        {"subject": "owner", "field": "tax number", "value": "111-22"},
        {"subject": "receiver", "field": "tax number", "value": "333 44"},
        {"subject": "owner", "field": "institution", "value": "First Bank", "key": "FB-1"},
        {"subject": "receiver", "field": "institution", "value": "First Bank plc", "key": "FB-1"},
        {"subject": "holdings", "field": "identification number", "row": 1, "value": "H-1"},
        {"subject": "holdings", "field": "identification number", "row": 2, "value": "H-2"},
        {"subject": "holdings", "field": "identification number", "row": 3, "value": "H-3"},
        {"subject": "owner", "field": "contact code", "row": 2, "value": "C-2"},
        {"subject": "owner", "field": "designated beneficiary", "value": "beneficiary two"},
        {"subject": "owner", "field": "delivery", "value": "in person"},
        {"subject": "owner", "field": "email address", "value": "ada@example.org"}
    ])
}

/// Answers that trigger missing lines, out-of-range rows on subject and item
/// repeats, an outside-selection finding, folded/digits constraint failures, an
/// unchecked key constraint, rule activation, and an undeclared subject.
fn mixed_fault_answers() -> Value {
    json!([
        {"subject": "owner", "field": "holder name", "value": "Ada Lovelace"},
        {"subject": "receiver", "field": "holder name", "value": "Ada King"},
        {"subject": "owner", "field": "legal name", "state": "new", "value": "Ada Lovelace"},
        {"subject": "owner", "field": "reference code", "state": "given", "value": "12-345"},
        {"subject": "owner", "field": "reference code", "state": "repeated", "value": "12 346"},
        {"subject": "owner", "field": "tax number", "value": "111-22"},
        {"subject": "receiver", "field": "tax number", "value": "(111) 22"},
        {"subject": "owner", "field": "institution", "value": "First Bank", "key": "FB-1"},
        {"subject": "receiver", "field": "institution", "value": "First Bank"},
        {"subject": "holdings", "field": "identification number", "row": 1, "value": "H-1"},
        {"subject": "holdings", "field": "identification number", "row": 3, "value": "H-3"},
        {"subject": "holdings", "field": "identification number", "row": 4, "value": "H-4"},
        {"subject": "owner", "field": "contact code", "row": 3, "value": "C-3"},
        {"subject": "owner", "field": "designated beneficiary", "value": "stranger"},
        {"subject": "owner", "field": "delivery", "value": "by post"},
        {"subject": "nobody", "field": "holder name", "value": "Ghost"}
    ])
}

fn kinds(findings: &Value, kind: &str) -> Vec<Value> {
    findings
        .as_array()
        .expect("findings")
        .iter()
        .filter(|f| f["kind"] == kind)
        .cloned()
        .collect()
}

fn missing(reply: &Value) -> Vec<Value> {
    kinds(&reply["findings"], "missing")
}

fn missing_of(reply: &Value, subject: &str, field: &str) -> Vec<Value> {
    missing(reply)
        .into_iter()
        .filter(|f| f["subject"] == subject && f["field"] == field)
        .collect()
}

fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| matches!(i, 8 | 13 | 18 | 23) || b.is_ascii_hexdigit())
}

fn normalize_uuids(value: &Value, seen: &mut HashMap<String, String>) -> Value {
    match value {
        Value::String(s) if is_uuid(s) => {
            let next = seen.len();
            let placeholder = seen
                .entry(s.clone())
                .or_insert_with(|| format!("<uuid:{next}>"))
                .clone();
            Value::String(placeholder)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| normalize_uuids(item, seen))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), normalize_uuids(v, seen)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Replaces store-local entity UUIDs with deterministic placeholders in
/// encounter order so two stores' check replies can be compared for exact
/// structural and semantic equality while preserving UUID co-reference.
fn canonical_uuids(value: &Value) -> Value {
    let mut seen = HashMap::new();
    normalize_uuids(value, &mut seen)
}

#[tokio::test(flavor = "multi_thread")]
async fn export_replay_preserves_subjects_state_repeats_selects_and_constraints() {
    let original = Store::new();
    let loaded = original.load(roundtrip_form()).await;
    assert_eq!(loaded["warnings"], json!([]), "{loaded}");

    let exported = original.export().await;
    let subject_count = exported["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .filter(|n| n["type"] == "form_subject")
        .count();
    assert_eq!(subject_count, 6, "{exported}");

    let replayed = Store::new();
    replayed.replay(exported.clone()).await;
    let again = replayed.export().await;
    assert_eq!(again, exported);

    // 1. Complete, valid answers satisfy both stores identically.
    let valid_original = original.check(&[FORM_ID], complete_answers()).await;
    let valid_replayed = replayed.check(&[FORM_ID], complete_answers()).await;
    assert_eq!(valid_original["consistent"], true, "{valid_original}");
    assert_eq!(valid_original["findings"], json!([]), "{valid_original}");
    assert_eq!(
        valid_original["unplaced_answers"],
        json!([]),
        "{valid_original}"
    );
    assert_eq!(
        valid_original["answers_not_asked"],
        json!([]),
        "{valid_original}"
    );
    assert_eq!(
        valid_original["constraints_unchecked"],
        json!([]),
        "{valid_original}"
    );
    assert_eq!(valid_original["lines_not_asked"], 1, "{valid_original}");
    assert_eq!(
        canonical_uuids(&valid_replayed),
        canonical_uuids(&valid_original)
    );

    // 2. Empty answers surface every required line, state, repeat, and group.
    let empty_original = original.check(&[FORM_ID], json!([])).await;
    let empty_replayed = replayed.check(&[FORM_ID], json!([])).await;
    assert_eq!(empty_original["consistent"], false, "{empty_original}");
    assert_eq!(empty_original["lines_not_asked"], 1, "{empty_original}");
    let legal_states: Vec<Value> = missing_of(&empty_original, "owner", "legal name")
        .iter()
        .map(|f| f["state"].clone())
        .collect();
    assert_eq!(
        legal_states,
        vec![json!("former"), json!("new")],
        "{empty_original}"
    );
    let holding_missing = missing_of(&empty_original, "holdings", "identification number");
    let holding_rows: Vec<Value> = holding_missing.iter().map(|f| f["row"].clone()).collect();
    assert_eq!(
        holding_rows,
        vec![json!(1), json!(2), json!(3)],
        "{empty_original}"
    );
    assert!(
        holding_missing
            .iter()
            .all(|f| f["known_to"] == "receiver" && f["filled_by"] == "owner"),
        "{empty_original}"
    );
    let contact_missing = missing_of(&empty_original, "owner", "contact code");
    assert_eq!(contact_missing.len(), 1, "{empty_original}");
    assert_eq!(contact_missing[0]["row"], Value::Null, "{empty_original}");
    assert_eq!(
        contact_missing[0]["necessity"], "at_least_one_row",
        "{empty_original}"
    );
    assert_eq!(
        missing(&empty_original)
            .iter()
            .filter(|f| f["group"] == "notice")
            .count(),
        1,
        "{empty_original}"
    );
    assert!(
        missing_of(&empty_original, "owner", "note").is_empty(),
        "{empty_original}"
    );
    assert!(
        missing_of(&empty_original, "postal address", "street").is_empty(),
        "{empty_original}"
    );
    assert_eq!(
        canonical_uuids(&empty_replayed),
        canonical_uuids(&empty_original)
    );

    // 3. Mixed faults exercise every feature on both stores.
    let fault_original = original.check(&[FORM_ID], mixed_fault_answers()).await;
    let fault_replayed = replayed.check(&[FORM_ID], mixed_fault_answers()).await;
    assert_eq!(fault_original["consistent"], false, "{fault_original}");
    assert_eq!(fault_original["lines_not_asked"], 0, "{fault_original}");
    assert_eq!(
        kinds(&fault_original["findings"], "constraint_unmet").len(),
        3,
        "{fault_original}"
    );
    let outside = kinds(&fault_original["findings"], "subject_outside_selection");
    assert_eq!(outside.len(), 1, "{fault_original}");
    assert_eq!(
        outside[0]["allowed"],
        json!(["beneficiary one", "beneficiary two"]),
        "{fault_original}"
    );
    assert_eq!(
        fault_original["constraints_unchecked"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "{fault_original}"
    );
    assert_eq!(
        fault_original["unplaced_answers"].as_array().map(Vec::len),
        Some(3),
        "{fault_original}"
    );
    let missing_legal = missing_of(&fault_original, "owner", "legal name");
    assert_eq!(missing_legal.len(), 1, "{fault_original}");
    assert_eq!(missing_legal[0]["state"], "former", "{fault_original}");
    let missing_holding_rows: Vec<Value> =
        missing_of(&fault_original, "holdings", "identification number")
            .iter()
            .map(|f| f["row"].clone())
            .collect();
    assert_eq!(missing_holding_rows, vec![json!(2)], "{fault_original}");
    assert_eq!(
        missing_of(&fault_original, "owner", "contact code").len(),
        1,
        "{fault_original}"
    );
    assert_eq!(
        missing_of(&fault_original, "owner", "designated beneficiary").len(),
        1,
        "{fault_original}"
    );
    assert_eq!(
        missing_of(&fault_original, "postal address", "street").len(),
        1,
        "{fault_original}"
    );
    assert_eq!(
        canonical_uuids(&fault_replayed),
        canonical_uuids(&fault_original)
    );

    // 4. Key-compared constraint mismatch matches across stores.
    let mut key_mismatch = complete_answers();
    let receiver_institution = key_mismatch
        .as_array_mut()
        .expect("answers")
        .iter_mut()
        .find(|a| a["subject"] == "receiver" && a["field"] == "institution")
        .expect("receiver institution answer");
    receiver_institution["key"] = json!("FB-2");
    let key_original = original.check(&[FORM_ID], key_mismatch.clone()).await;
    let key_replayed = replayed.check(&[FORM_ID], key_mismatch).await;
    assert_eq!(key_original["consistent"], false, "{key_original}");
    assert_eq!(
        kinds(&key_original["findings"], "constraint_unmet").len(),
        1,
        "{key_original}"
    );
    assert_eq!(
        canonical_uuids(&key_replayed),
        canonical_uuids(&key_original)
    );

    // 5. An answer for an unactivated subject is reported not asked on both stores.
    let unasked_answers = json!([
        {"subject": "owner", "field": "delivery", "value": "in person"},
        {"subject": "postal address", "field": "street", "value": "1 Main St"}
    ]);
    let unasked_original = original.check(&[FORM_ID], unasked_answers.clone()).await;
    let unasked_replayed = replayed.check(&[FORM_ID], unasked_answers).await;
    assert_eq!(unasked_original["consistent"], false, "{unasked_original}");
    assert_eq!(unasked_original["lines_not_asked"], 1, "{unasked_original}");
    let not_asked = unasked_original["answers_not_asked"]
        .as_array()
        .expect("answers_not_asked");
    assert_eq!(not_asked.len(), 1, "{unasked_original}");
    assert_eq!(
        not_asked[0]["subject"], "postal address",
        "{unasked_original}"
    );
    assert_eq!(
        canonical_uuids(&unasked_replayed),
        canonical_uuids(&unasked_original)
    );
}
