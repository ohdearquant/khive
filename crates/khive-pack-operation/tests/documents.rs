//! Documents in an operation (ADR-222 Amendment 8), run against an in-memory store with the
//! kg, forms and operation packs installed. The application form requires a zoning
//! certificate, a document type the municipality issues. A step that acts on the application
//! and has no act yet leads the frontier to that requiring line, and a missing certificate is
//! one `document_missing` item under the slot whose issuer classes hold the municipality.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    runtime_error_value, DomainDisposition, KhiveRuntime, PackRegistry, RequestIdentity,
    RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "permit-types";
const OFFICE: &str = "office-1";
const APPLICATION: &str = "building-permit-application";
const CERTIFICATE: &str = "zoning-certificate";
const LINE: &str = "Zoning certificate for the parcel";
const FILL: &str = "fill-application";
const ISSUE_CERTIFICATE: &str = "issue-zoning-certificate";
const SUBMIT: &str = "submit-application";
const LOAD_ORDER: &str =
    "document types load before the operation types that name them, so load it with forms.load first";

fn day(n: u32) -> String {
    format!("2030-01-0{n}T09:00:00Z")
}

fn author() -> RequestIdentity {
    RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("type-author".to_owned()),
        ..Default::default()
    }
}

fn office() -> RequestIdentity {
    RequestIdentity {
        namespace: "local".to_owned(),
        actor_id: Some(OFFICE.to_owned()),
        visible_namespaces: vec![TYPES.to_owned()],
        ..Default::default()
    }
}

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

impl Store {
    /// A store with no form loaded.
    fn empty() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some(OFFICE.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(OFFICE.to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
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

    /// A store with the certificate and the application loaded and the permit type defined.
    async fn new() -> Self {
        let store = Self::empty();
        store.load_forms().await;
        store
            .define(json!({"operation_types": [permit_type()]}))
            .await;
        store
    }

    async fn dispatch(
        &self,
        identity: RequestIdentity,
        verb: &str,
        mut params: Value,
    ) -> Result<Value, Value> {
        if identity.namespace == TYPES {
            params["namespace"] = json!(TYPES);
        }
        self.registry
            .dispatch_with_identity(verb, params, Some(identity))
            .await
            .map_err(|error| runtime_error_value(error, DomainDisposition::NotCommitted))
    }

    async fn call(&self, identity: RequestIdentity, verb: &str, params: Value) -> Value {
        self.dispatch(identity, verb, params.clone())
            .await
            .unwrap_or_else(|error| panic!("{verb} {params}: {error}"))
    }

    async fn refused(&self, identity: RequestIdentity, verb: &str, params: Value) -> String {
        match self.dispatch(identity, verb, params.clone()).await {
            Ok(reply) => panic!("{verb} {params} was accepted: {reply}"),
            Err(error) => error.to_string(),
        }
    }

    /// The certificate first: a requiring line names a type already loaded.
    async fn load_forms(&self) {
        for document in [certificate_form(), application_form()] {
            let loaded = self
                .call(author(), "forms.load", json!({"document": document}))
                .await;
            assert_eq!(loaded["loaded"], true, "{loaded}");
        }
    }

    async fn define(&self, document: Value) -> Value {
        self.call(author(), "operation.define", json!({"document": document}))
            .await
    }

    async fn refused_define(&self, document: Value) -> String {
        self.refused(author(), "operation.define", json!({"document": document}))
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

    async fn permit(&self) -> String {
        self.open("permit", bound()).await
    }

    async fn record(&self, operation: &str, items: Value) {
        self.call(
            office(),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await;
    }

    async fn frontier_as_of(&self, operation: &str, as_of: Option<String>) -> Value {
        let mut params = json!({"operation": operation});
        if let Some(as_of) = as_of {
            params["as_of"] = json!(as_of);
        }
        self.call(office(), "operation.frontier", params).await
    }

    async fn frontier(&self, operation: &str) -> Value {
        self.frontier_as_of(operation, None).await
    }
}

fn fields() -> Value {
    json!([
        {"name": "parcel number", "definition": "The number a parcel is registered under.", "value_type": "text"}
    ])
}

fn certificate_form() -> Value {
    json!({
        "form_id": "ZC-1",
        "revision": "2030-01",
        "title": "Zoning certificate",
        "source": {"url": "https://forms.example/ZC-1.pdf", "sha256": "1".repeat(64)},
        "document_type": {"id": CERTIFICATE, "name": "Zoning certificate", "origin": "third_party", "issuer_class": "municipality"},
        "subjects": [{"id": "holder", "kind": "party", "role": "holder"}],
        "terms": {"kinds": ["party"], "roles": ["holder", "applicant"]},
        "fields": fields(),
        "items": [{"label": "Parcel", "page": 1, "order": 1, "item_kind": "text",
            "relation": "states", "about": "holder", "field": "parcel number"}]
    })
}

fn application_form() -> Value {
    json!({
        "form_id": "BP-1",
        "revision": "2030-01",
        "title": "Building permit application",
        "source": {"url": "https://forms.example/BP-1.pdf", "sha256": "2".repeat(64)},
        "document_type": {"id": APPLICATION, "name": "Building permit application", "origin": "applicant"},
        "subjects": [{"id": "applicant", "kind": "party", "role": "applicant"}],
        "fields": fields(),
        "items": [
            {"label": "Parcel number", "page": 1, "order": 1, "item_kind": "text",
                "filled_by": "applicant", "about": "applicant", "field": "parcel number"},
            {"label": LINE, "page": 1, "order": 2, "item_kind": "attachment",
                "relation": "requires", "filled_by": "applicant", "document_type": CERTIFICATE}
        ]
    })
}

/// The applicant fills and submits the application after the municipality issues the
/// certificate, then the municipality issues the permit.
fn permit_type() -> Value {
    json!({
        "id": "permit",
        "version": 1,
        "slots": [
            {"name": "applicant"},
            {"name": "municipality", "issuer_classes": ["municipality"]}
        ],
        "steps": [
            {"name": FILL, "by": "applicant", "act": "fill", "document_type": APPLICATION},
            {"name": ISSUE_CERTIFICATE, "by": "municipality", "act": "issue", "document_type": CERTIFICATE},
            {"name": SUBMIT, "by": "applicant", "act": "submit", "after": [ISSUE_CERTIFICATE], "document_type": APPLICATION},
            {"name": "issue-permit", "by": "municipality", "act": "issue", "after": [SUBMIT], "outcome": true}
        ]
    })
}

fn city() -> Value {
    json!({"kind": "office", "key": "city"})
}

fn bound() -> Value {
    json!({"applicant": {"kind": "person", "key": "a1"}, "municipality": city()})
}

fn act(key: &str, step: &str) -> Value {
    json!({"kind": "act", "key": key, "step": step})
}

fn document(key: &str, document_type: &str) -> Value {
    json!({"kind": "document", "key": key, "document_type": document_type,
        "reference": "ZC-2030-17", "digest": format!("sha256:{}", "3".repeat(64))})
}

fn items(frontier: &Value) -> Vec<Value> {
    frontier["items"]
        .as_array()
        .unwrap_or_else(|| panic!("items: {frontier}"))
        .clone()
}

fn missing(frontier: &Value) -> Vec<Value> {
    items(frontier)
        .into_iter()
        .filter(|item| item["kind"] == "document_missing")
        .collect()
}

fn of_step(frontier: &Value, kind: &str, step: &str) -> Vec<Value> {
    items(frontier)
        .into_iter()
        .filter(|item| item["kind"] == kind && item["step"] == step)
        .collect()
}

/// #6892 section 4.9 row 9: with the application filled and no certificate, the submission is
/// blocked and the certificate is one item for the bound municipality, carrying the step that
/// issues it in place of that step's own owed item.
#[tokio::test]
async fn a_missing_certificate_is_one_item_for_the_municipality_with_its_issue_step() {
    let store = Store::new().await;
    let operation = store.permit().await;
    store.record(&operation, json!([act("fill-1", FILL)])).await;
    let frontier = store.frontier(&operation).await;

    let missing = missing(&frontier);
    assert_eq!(missing.len(), 1, "{frontier}");
    let item = &missing[0];
    assert_eq!(item["document_type"], CERTIFICATE, "{item}");
    assert_eq!(
        item["line"],
        json!({"form": "BP-1", "revision": "2030-01", "item": LINE, "necessity": "required"}),
        "{item}"
    );
    assert_eq!(item["steps"], json!([SUBMIT]), "{item}");
    assert_eq!(item["supplier"]["slot"], "municipality", "{item}");
    assert_eq!(item["supplier"]["identity"]["key"], "city", "{item}");
    assert_eq!(item["issued_by_step"]["step"], ISSUE_CERTIFICATE, "{item}");
    assert_eq!(
        item["issued_by_step"]["identity"], item["supplier"]["identity"],
        "{item}"
    );
    assert!(
        of_step(&frontier, "act_owed", ISSUE_CERTIFICATE).is_empty(),
        "the issue step is carried by the document item: {frontier}"
    );
    assert_eq!(
        of_step(&frontier, "act_blocked", SUBMIT).len(),
        1,
        "{frontier}"
    );
    assert_eq!(frontier["complete"], false, "{frontier}");
}

#[tokio::test]
async fn the_issue_act_and_the_certificate_recorded_together_leave_no_document_item() {
    let store = Store::new().await;
    let operation = store.permit().await;
    store
        .record(
            &operation,
            json!([
                act("fill-1", FILL),
                act("certificate-1", ISSUE_CERTIFICATE),
                document("zc-1", CERTIFICATE)
            ]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
    assert_eq!(
        of_step(&frontier, "act_owed", SUBMIT).len(),
        1,
        "{frontier}"
    );
}

#[tokio::test]
async fn a_certificate_alone_meets_the_line_and_leaves_the_issue_step_owed() {
    let store = Store::new().await;
    let operation = store.permit().await;
    store
        .record(
            &operation,
            json!([act("fill-1", FILL), document("zc-1", CERTIFICATE)]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
    assert_eq!(
        of_step(&frontier, "act_owed", ISSUE_CERTIFICATE).len(),
        1,
        "{frontier}"
    );
    assert_eq!(
        of_step(&frontier, "act_blocked", SUBMIT).len(),
        1,
        "{frontier}"
    );
}

/// The act of issuing is not the document: with the act recorded and no certificate, the
/// submission is owed and the certificate is still missing, with no issue step left to carry.
#[tokio::test]
async fn an_issue_act_alone_leaves_the_certificate_missing() {
    let store = Store::new().await;
    let operation = store.permit().await;
    store
        .record(
            &operation,
            json!([act("fill-1", FILL), act("certificate-1", ISSUE_CERTIFICATE)]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    let missing = missing(&frontier);
    assert_eq!(missing.len(), 1, "{frontier}");
    assert_eq!(missing[0]["steps"], json!([SUBMIT]), "{frontier}");
    assert!(missing[0].get("issued_by_step").is_none(), "{frontier}");
    assert_eq!(
        of_step(&frontier, "act_owed", SUBMIT).len(),
        1,
        "{frontier}"
    );
}

#[tokio::test]
async fn a_document_of_another_type_or_observed_after_as_of_meets_nothing() {
    let store = Store::new().await;
    let other = store.permit().await;
    store
        .record(
            &other,
            json!([act("fill-1", FILL), document("bp-1", APPLICATION)]),
        )
        .await;
    let frontier = store.frontier(&other).await;
    assert_eq!(missing(&frontier).len(), 1, "{frontier}");
    assert_eq!(missing(&frontier)[0]["document_type"], CERTIFICATE);

    let later = store.permit().await;
    let mut certificate = document("zc-1", CERTIFICATE);
    certificate["observed_at"] = json!(day(5));
    let mut filled = act("fill-1", FILL);
    filled["observed_at"] = json!(day(1));
    store.record(&later, json!([filled, certificate])).await;
    let before = store.frontier_as_of(&later, Some(day(3))).await;
    assert_eq!(missing(&before).len(), 1, "{before}");
    let after = store.frontier_as_of(&later, Some(day(6))).await;
    assert!(missing(&after).is_empty(), "{after}");
}

#[tokio::test]
async fn an_unbound_issuer_slot_is_named_and_a_class_no_slot_holds_is_named_alone() {
    let store = Store::new().await;
    let unbound = store
        .open(
            "permit",
            json!({"applicant": {"kind": "person", "key": "a1"}}),
        )
        .await;
    store.record(&unbound, json!([act("fill-1", FILL)])).await;
    let frontier = store.frontier(&unbound).await;
    let missing_unbound = missing(&frontier);
    assert_eq!(missing_unbound.len(), 1, "{frontier}");
    assert_eq!(
        missing_unbound[0]["supplier"],
        json!({"slot": "municipality"}),
        "{frontier}"
    );
    assert!(
        missing_unbound[0].get("issued_by_step").is_none(),
        "{frontier}"
    );

    let mut plain = permit_type();
    plain["id"] = json!("permit-plain");
    plain["slots"][1] = json!({"name": "municipality"});
    store.define(json!({"operation_types": [plain]})).await;
    let operation = store.open("permit-plain", bound()).await;
    store.record(&operation, json!([act("fill-1", FILL)])).await;
    let frontier = store.frontier(&operation).await;
    let missing = missing(&frontier);
    assert_eq!(missing.len(), 1, "{frontier}");
    assert_eq!(
        missing[0]["supplier"],
        json!({"issuer_class": "municipality"}),
        "{frontier}"
    );
    assert!(missing[0].get("issued_by_step").is_none(), "{frontier}");
    assert_eq!(
        of_step(&frontier, "act_owed", ISSUE_CERTIFICATE).len(),
        1,
        "an owed item is folded only into the slot's own document item: {frontier}"
    );
}

/// Filling and submitting both act on the application; the certificate it requires is one
/// item naming both steps.
#[tokio::test]
async fn two_steps_on_one_document_type_give_one_item() {
    let store = Store::new().await;
    let operation = store.permit().await;
    let frontier = store.frontier(&operation).await;
    let missing = missing(&frontier);
    assert_eq!(missing.len(), 1, "{frontier}");
    assert_eq!(missing[0]["steps"], json!([FILL, SUBMIT]), "{frontier}");
}

#[tokio::test]
async fn record_refuses_a_document_type_the_forms_pack_has_not_loaded_and_writes_nothing() {
    let store = Store::new().await;
    let operation = store.permit().await;
    let refused = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [act("fill-1", FILL), document("survey-1", "survey-plan")]}),
        )
        .await;
    assert!(refused.contains("unknown_document_type"), "{refused}");
    assert!(
        refused.contains("document type \\\"survey-plan\\\" is not loaded")
            || refused.contains("document type \"survey-plan\" is not loaded"),
        "{refused}"
    );
    let frontier = store.frontier(&operation).await;
    assert_eq!(
        of_step(&frontier, "act_owed", FILL).len(),
        1,
        "the act beside the refused document is not recorded: {frontier}"
    );
}

#[tokio::test]
async fn define_refuses_issuer_classes_bound_twice_or_empty() {
    let store = Store::new().await;
    let mut twice = permit_type();
    twice["id"] = json!("permit-twice");
    twice["slots"][0] = json!({"name": "applicant", "issuer_classes": ["municipality"]});
    let refused = store
        .refused_define(json!({"operation_types": [twice]}))
        .await;
    assert!(refused.contains("duplicate_issuer_class"), "{refused}");
    assert!(refused.contains("municipality"), "{refused}");

    let mut in_one = permit_type();
    in_one["id"] = json!("permit-in-one");
    in_one["slots"][1] =
        json!({"name": "municipality", "issuer_classes": ["municipality", "municipality"]});
    let refused = store
        .refused_define(json!({"operation_types": [in_one]}))
        .await;
    assert!(refused.contains("duplicate_issuer_class"), "{refused}");

    let mut empty = permit_type();
    empty["id"] = json!("permit-empty");
    empty["slots"][1] = json!({"name": "municipality", "issuer_classes": []});
    let refused = store
        .refused_define(json!({"operation_types": [empty]}))
        .await;
    assert!(refused.contains("invalid_document"), "{refused}");
}

/// A step type that names a document type the forms pack has not loaded is refused, standing
/// alone or given inside a type, and nothing is published: the same document is published
/// afresh once the forms are loaded.
#[tokio::test]
async fn define_refuses_a_document_type_not_yet_loaded_and_says_the_load_order() {
    let store = Store::empty();
    let alone = json!({"step_types": [{"id": "certify", "version": 1, "by": "municipality", "document_type": CERTIFICATE}]});
    let refused = store.refused_define(alone.clone()).await;
    assert!(refused.contains("unknown_document_type"), "{refused}");
    assert!(refused.contains("certify"), "{refused}");
    assert!(refused.contains(LOAD_ORDER), "{refused}");

    let in_type = json!({"operation_types": [permit_type()]});
    let refused = store.refused_define(in_type.clone()).await;
    assert!(refused.contains("unknown_document_type"), "{refused}");
    assert!(refused.contains(LOAD_ORDER), "{refused}");

    store.load_forms().await;
    let published = store.define(alone).await;
    assert_eq!(
        published["step_types_published"][0]["id"], "certify",
        "{published}"
    );
    let published = store.define(in_type).await;
    assert_eq!(published["published"][0]["id"], "permit", "{published}");
}

#[tokio::test]
async fn a_pinned_step_cannot_name_a_document_type() {
    let store = Store::new().await;
    let refused = store
        .refused_define(json!({
            "step_types": [{"id": "stamp", "version": 1, "by": "municipality"}],
            "operation_types": [{
                "id": "stamped",
                "version": 1,
                "slots": [{"name": "municipality"}],
                "steps": [
                    {"name": "stamp", "step_type": {"id": "stamp", "version": 1}, "document_type": CERTIFICATE},
                    {"name": "issue", "by": "municipality", "after": ["stamp"], "outcome": true}
                ]
            }]
        }))
        .await;
    assert!(refused.contains("pinned_step_shape"), "{refused}");
    assert!(refused.contains("document_type"), "{refused}");
}

/// The document type a step acts on and the issuer classes of a slot are in the published
/// bytes: the same type published again is already published, and the same id and version
/// without either is a different definition.
#[tokio::test]
async fn document_types_and_issuer_classes_are_in_the_published_bytes() {
    let store = Store::new().await;
    let again = store
        .define(json!({"operation_types": [permit_type()]}))
        .await;
    assert_eq!(again["already_published"][0]["id"], "permit", "{again}");
    assert!(
        again["already_published"][0]["digest"].is_string(),
        "{again}"
    );

    let mut no_documents = permit_type();
    for step in no_documents["steps"].as_array_mut().expect("steps") {
        step.as_object_mut().expect("step").remove("document_type");
    }
    let refused = store
        .refused_define(json!({"operation_types": [no_documents]}))
        .await;
    assert!(
        refused.contains("is published with a different definition"),
        "document_type is in the bytes: {refused}"
    );

    let mut no_classes = permit_type();
    no_classes["slots"][1] = json!({"name": "municipality"});
    let refused = store
        .refused_define(json!({"operation_types": [no_classes]}))
        .await;
    assert!(
        refused.contains("is published with a different definition"),
        "issuer_classes is in the bytes: {refused}"
    );
}
