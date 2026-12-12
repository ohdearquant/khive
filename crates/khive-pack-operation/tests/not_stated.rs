//! Explicit unstated necessity in the Forms-to-Operations read (ADR-223 Amendment 2 F6).

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "unstated-types";
const APPLICATION: &str = "application";
const SUPPORT: &str = "supporting-copy";
const PHOTO: &str = "optional-photograph";

struct Scenario {
    necessity: Option<Value>,
    subjects: bool,
    owner_required: bool,
    owner_bound: bool,
    rule: bool,
    rule_necessity: Option<Value>,
    learned: bool,
}

impl Default for Scenario {
    fn default() -> Self {
        Self {
            necessity: Some(json!("not_stated")),
            subjects: true,
            owner_required: true,
            owner_bound: true,
            rule: false,
            rule_necessity: None,
            learned: false,
        }
    }
}

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
    operation: String,
}

fn party(key: &str) -> Value {
    json!({"kind": "party", "key": key})
}

fn city() -> Value {
    json!({"kind": "office", "key": "city"})
}

fn held_form(id: &str, issuer: bool) -> Value {
    let mut document_type = json!({"id": id, "name": id, "origin": "applicant"});
    if issuer {
        document_type["origin"] = json!("third_party");
        document_type["issuer_class"] = json!("municipality");
    }
    json!({
        "form_id": id, "revision": "r1", "title": id,
        "source": {"url": format!("https://forms.example/{id}.pdf"), "sha256": "1".repeat(64)},
        "document_type": document_type,
        "terms": {"kinds": ["party"], "roles": ["applicant", "owner"]},
        "fields": [{"name": "Reference", "definition": "The source reference.", "value_type": "text"}],
        "items": [{"label": "Reference", "page": 1, "order": 1, "item_kind": "text",
            "relation": "states", "field": "Reference"}]
    })
}

fn application(scenario: &Scenario) -> Value {
    let mut supporting = json!({
        "label": "Supporting copy", "page": 1, "order": 1, "item_kind": "attachment",
        "relation": "requires", "filled_by": "applicant", "document_type": SUPPORT
    });
    let mut photograph = json!({
        "label": "Photograph", "page": 1, "order": 2, "item_kind": "attachment",
        "relation": "requires", "filled_by": "applicant", "document_type": PHOTO,
        "necessity": "optional"
    });
    if let Some(necessity) = &scenario.necessity {
        supporting["necessity"] = necessity.clone();
    }
    if scenario.subjects {
        supporting["about"] = json!("owner");
        photograph["about"] = json!("owner");
    }
    let mut form = json!({
        "form_id": "APP", "revision": "r1", "title": "Application",
        "source": {"url": "https://forms.example/app.pdf", "sha256": "2".repeat(64)},
        "document_type": {"id": APPLICATION, "name": "Application", "origin": "applicant"},
        "items": [supporting, photograph]
    });
    if scenario.subjects {
        form["subjects"] = json!([
            {"id": "applicant", "kind": "party", "role": "applicant"},
            {"id": "owner", "kind": "party", "role": "owner"}
        ]);
    }
    if scenario.rule {
        form["fields"] = json!([{
            "name": "Needs support", "definition": "Whether the supporting section applies.",
            "value_type": "choice", "exclusive": true,
            "values": [{"name": "yes", "definition": "It applies."},
                {"name": "no", "definition": "It does not apply."}]
        }]);
        form["sections"] = json!([{"label": "Supporting evidence", "order": 1}]);
        form["items"][0]["section"] = json!("Supporting evidence");
        form["items"].as_array_mut().unwrap().push(json!({
            "label": "Needs support", "page": 1, "order": 3, "item_kind": "choice",
            "filled_by": "applicant", "about": "applicant", "field": "Needs support",
            "necessity": "optional"
        }));
        form["rules"] = json!([{
            "text": "If support is needed, complete Supporting evidence", "page": 1,
            "depends_on": [{"field": "Needs support", "value": "yes"}],
            "enables": [{"section": "Supporting evidence"}]
        }]);
        if let Some(necessity) = &scenario.rule_necessity {
            form["rules"][0]["enables"] = json!([{"item": "Supporting copy"}]);
            form["rules"][0]["necessity"] = necessity.clone();
        }
        if scenario.learned {
            form["rules"][0].as_object_mut().unwrap().remove("page");
            form["rules"][0]["origin"] = json!("learned");
            form["rules"][0]["evidence"] = json!(["operation-record:historical-support"]);
        }
    }
    form
}

impl Store {
    async fn new(scenario: Scenario) -> Self {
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
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("clerk".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).expect("packs");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("schema");
        runtime.install_edge_rules(registry.all_edge_rules());
        let mut store = Self {
            registry,
            _runtime: runtime,
            operation: String::new(),
        };
        for document in [
            held_form(SUPPORT, true),
            held_form(PHOTO, false),
            application(&scenario),
        ] {
            store
                .call(TYPES, "forms.load", json!({"document": document}))
                .await;
        }
        store.call(TYPES, "operation.define", json!({"document": {"operation_types": [{
            "id": "application", "version": 1,
            "slots": [
                {"name": "applicant", "kind": "party", "role": "applicant"},
                {"name": "owner", "kind": "party", "role": "owner", "required": scenario.owner_required},
                {"name": "municipality", "issuer_classes": ["municipality"]}
            ],
            "steps": [{"name": "submit", "by": "applicant", "outcome": true,
                "document_type": APPLICATION, "documents_required": true}]
        }]}})).await;
        let mut bindings = json!({"applicant": party("applicant-1"), "municipality": city()});
        if scenario.owner_bound {
            bindings["owner"] = party("owner-1");
        }
        store.operation = store
            .call(
                "local",
                "operation.open",
                json!({
                    "type": "application", "bindings": bindings
                }),
            )
            .await["operation_id"]
            .as_str()
            .unwrap()
            .to_owned();
        store
    }

    async fn call(&self, namespace: &str, verb: &str, mut params: Value) -> Value {
        if namespace == TYPES {
            params["namespace"] = json!(TYPES);
        }
        self.registry
            .dispatch_with_identity(
                verb,
                params.clone(),
                Some(RequestIdentity {
                    namespace: namespace.to_owned(),
                    actor_id: Some("clerk".to_owned()),
                    visible_namespaces: vec![TYPES.to_owned()],
                    ..Default::default()
                }),
            )
            .await
            .unwrap_or_else(|error| panic!("{verb} {params}: {error}"))
    }

    async fn frontier(&self) -> Value {
        self.call(
            "local",
            "operation.frontier",
            json!({"operation": self.operation}),
        )
        .await
    }

    async fn document(&self, document_type: &str, issuer: Option<Value>) {
        let mut item = json!({"kind": "document", "key": document_type,
            "document_type": document_type, "reference": "source-17",
            "digest": format!("sha256:{}", "3".repeat(64))});
        if let Some(issuer) = issuer {
            item["issued_by"] = issuer;
        }
        self.call(
            "local",
            "operation.record",
            json!({"operation": self.operation, "items": [item]}),
        )
        .await;
    }
}

fn no_document_hold(frontier: &Value) {
    let items = frontier["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .filter(|item| item["kind"] == "document_missing")
            .count(),
        0,
        "{frontier}"
    );
    assert!(
        items
            .iter()
            .any(|item| item["kind"] == "act_owed" && item["step"] == "submit"),
        "{frontier}"
    );
    assert!(
        !items
            .iter()
            .any(|item| item["kind"] == "act_blocked" && item["step"] == "submit"),
        "{frontier}"
    );
    assert!(
        !frontier.to_string().contains("\"unattested\""),
        "{frontier}"
    );
}

#[tokio::test]
async fn unstated_and_optional_are_counted_apart_and_hold_no_submission() {
    for subjects in [false, true] {
        let store = Store::new(Scenario {
            subjects,
            ..Default::default()
        })
        .await;
        let frontier = store.frontier().await;
        assert_eq!(
            frontier["lines_not_owed"],
            json!({"optional": 1, "no_necessity": 1})
        );
        no_document_hold(&frontier);
        // An unattested document must not turn a non-owed line into a gap or a hold.
        store.document(SUPPORT, Some(party("applicant-1"))).await;
        let frontier = store.frontier().await;
        assert_eq!(frontier["lines_not_owed"]["no_necessity"], 1, "{frontier}");
        no_document_hold(&frontier);
    }
}

#[tokio::test]
async fn a_satisfying_document_removes_only_its_non_owed_count() {
    let store = Store::new(Scenario::default()).await;
    store.document(SUPPORT, Some(city())).await;
    let frontier = store.frontier().await;
    assert_eq!(
        frontier["lines_not_owed"],
        json!({"optional": 1, "no_necessity": 0})
    );
    no_document_hold(&frontier);
    store.document(PHOTO, None).await;
    let frontier = store.frontier().await;
    assert_eq!(
        frontier["lines_not_owed"],
        json!({"optional": 0, "no_necessity": 0})
    );
    no_document_hold(&frontier);
}

#[tokio::test]
async fn optional_unbound_subject_slots_take_precedence_over_non_owed_counts() {
    let store = Store::new(Scenario {
        owner_required: false,
        owner_bound: false,
        ..Default::default()
    })
    .await;
    let frontier = store.frontier().await;
    assert_eq!(
        frontier["lines_not_asked"]["optional_slot_unbound"], 2,
        "{frontier}"
    );
    assert_eq!(
        frontier["lines_not_owed"],
        json!({"optional": 0, "no_necessity": 0})
    );
    assert_eq!(frontier["lines_waiting"]["slot_unbound"], 0, "{frontier}");
    no_document_hold(&frontier);
}

#[tokio::test]
async fn unbound_required_subject_slots_do_not_make_unstated_lines_owed() {
    let store = Store::new(Scenario {
        owner_bound: false,
        ..Default::default()
    })
    .await;
    let frontier = store.frontier().await;
    assert_eq!(
        frontier["lines_not_owed"],
        json!({"optional": 1, "no_necessity": 1})
    );
    assert_eq!(frontier["lines_waiting"]["slot_unbound"], 0, "{frontier}");
    no_document_hold(&frontier);
}

#[tokio::test]
async fn a_disabled_rule_precedes_optional_unbound_slot_and_unstated_counts() {
    let store = Store::new(Scenario {
        owner_required: false,
        owner_bound: false,
        rule: true,
        ..Default::default()
    })
    .await;
    let frontier = store.frontier().await;
    assert_eq!(
        frontier["lines_not_asked"],
        json!({"rule": 1, "optional_slot_unbound": 1, "not_this_type": 0}),
        "{frontier}"
    );
    assert_eq!(
        frontier["lines_not_owed"],
        json!({"optional": 0, "no_necessity": 0})
    );
    no_document_hold(&frontier);
}

#[tokio::test]
async fn learned_forms_rules_add_no_operation_rule_counts_or_inactive_steps() {
    let control = Store::new(Scenario::default()).await;
    let baseline = control.frontier().await;
    let learned = Store::new(Scenario {
        rule: true,
        learned: true,
        ..Default::default()
    })
    .await;
    for premise_holds in [false, true] {
        if premise_holds {
            learned
                .call(
                    "local",
                    "operation.record",
                    json!({"operation": learned.operation, "items": [{
                        "kind": "fact", "key": "support-is-needed", "field": "Needs support",
                        "value": "yes", "identity": party("applicant-1")
                    }]}),
                )
                .await;
        }
        let frontier = learned.frontier().await;
        assert_eq!(frontier["lines_not_asked"]["rule"], 0, "{frontier}");
        assert_eq!(frontier["lines_not_asked"], baseline["lines_not_asked"]);
        assert_eq!(frontier["lines_not_owed"], baseline["lines_not_owed"]);
        assert_eq!(frontier["not_asked"]["count"], 0, "{frontier}");
        assert!(!frontier["not_asked"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["reason"] == "not_activated"));
        no_document_hold(&frontier);
    }
    // The same false printed rule really does suppress its conclusion and increment the
    // Operation count. The learned assertions must not pass because no rule was consulted.
    let printed = Store::new(Scenario {
        rule: true,
        ..Default::default()
    })
    .await;
    let frontier = printed.frontier().await;
    assert_eq!(frontier["lines_not_asked"]["rule"], 1, "{frontier}");
    assert_eq!(frontier["lines_not_owed"]["no_necessity"], 0);
}

#[tokio::test]
async fn omitted_and_null_necessity_on_subject_forms_still_require_the_document() {
    for necessity in [None, Some(Value::Null)] {
        let store = Store::new(Scenario {
            necessity,
            ..Default::default()
        })
        .await;
        store.document(SUPPORT, Some(party("applicant-1"))).await;
        let frontier = store.frontier().await;
        let items = frontier["items"].as_array().unwrap();
        let missing = items
            .iter()
            .find(|item| item["kind"] == "document_missing")
            .expect("default required document gap");
        assert_eq!(missing["document_type"], SUPPORT);
        assert_eq!(missing["unattested"].as_array().unwrap().len(), 1);
        assert!(
            items
                .iter()
                .any(|item| item["kind"] == "act_blocked" && item["step"] == "submit"),
            "{frontier}"
        );
        assert_eq!(
            frontier["lines_not_owed"],
            json!({"optional": 1, "no_necessity": 0})
        );
    }
}

#[tokio::test]
async fn a_rule_can_require_an_otherwise_optional_document() {
    let store = Store::new(Scenario {
        necessity: Some(json!("optional")),
        rule: true,
        rule_necessity: Some(json!("required")),
        ..Default::default()
    })
    .await;
    let before = store.frontier().await;
    no_document_hold(&before);
    assert_eq!(before["lines_not_asked"]["rule"], 1, "{before}");

    store
        .call(
            "local",
            "operation.record",
            json!({"operation": store.operation, "items": [{
                "kind": "fact", "key": "support-is-needed", "field": "Needs support",
                "value": "yes", "identity": party("applicant-1")
            }]}),
        )
        .await;
    let frontier = store.frontier().await;
    let missing = frontier["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "document_missing")
        .expect("the supporting document is required");
    assert_eq!(missing["document_type"], SUPPORT, "{frontier}");
    assert_eq!(frontier["lines_not_asked"]["rule"], 0, "{frontier}");
}
