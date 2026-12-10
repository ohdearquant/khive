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
/// certificate, then the municipality issues the permit. Submitting hands the application in
/// with the documents it requires; filling does not.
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
            {"name": SUBMIT, "by": "applicant", "act": "submit", "after": [ISSUE_CERTIFICATE], "document_type": APPLICATION, "documents_required": true},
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

/// A document record. A certificate names the municipality the permit binds as its issuer, so
/// it meets the certificate's requiring line (ADR-222 A11.3).
fn document(key: &str, document_type: &str) -> Value {
    let issuer = (document_type == CERTIFICATE).then(city);
    issued(key, document_type, issuer)
}

/// A document record naming `issuer` as `issued_by`, or no issuer.
fn issued(key: &str, document_type: &str, issuer: Option<Value>) -> Value {
    let mut record = json!({"kind": "document", "key": key, "document_type": document_type,
        "reference": "ZC-2030-17", "digest": format!("sha256:{}", "3".repeat(64))});
    if let Some(issuer) = issuer {
        record["issued_by"] = issuer;
    }
    record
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
    let blocked = of_step(&frontier, "act_blocked", SUBMIT);
    assert_eq!(blocked.len(), 1, "{frontier}");
    assert_eq!(
        blocked[0]["waits_on"][0]["step"], ISSUE_CERTIFICATE,
        "{frontier}"
    );
    let unmet = blocked[0]["documents_unmet"]
        .as_array()
        .unwrap_or_else(|| panic!("documents_unmet: {frontier}"));
    assert_eq!(unmet.len(), 1, "{frontier}");
    assert_eq!(unmet[0]["document_type"], CERTIFICATE, "{frontier}");
    assert_eq!(unmet[0]["line"], item["line"], "{frontier}");
    assert_eq!(unmet[0]["supplier"], item["supplier"], "{frontier}");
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

fn step_status(frontier: &Value, step: &str) -> Value {
    frontier["steps"]
        .as_array()
        .unwrap_or_else(|| panic!("steps: {frontier}"))
        .iter()
        .find(|row| row["step"] == step)
        .unwrap_or_else(|| panic!("step {step}: {frontier}"))["status"]
        .clone()
}

/// Row 17 (ADR-222 A9.9). The act of issuing is not the document: with the act recorded and
/// no certificate, the certificate is still missing with no issue step left to carry, and the
/// submission is held back for it, naming the line and the municipality, until the
/// certificate is recorded.
#[tokio::test]
async fn an_issue_act_alone_leaves_submission_blocked_on_the_certificate() {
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
    assert!(
        of_step(&frontier, "act_owed", SUBMIT).is_empty(),
        "{frontier}"
    );
    let blocked = of_step(&frontier, "act_blocked", SUBMIT);
    assert_eq!(blocked.len(), 1, "{frontier}");
    assert!(blocked[0].get("waits_on").is_none(), "{frontier}");
    assert_eq!(
        blocked[0]["documents_unmet"],
        json!([{
            "document_type": CERTIFICATE,
            "line": {"form": "BP-1", "revision": "2030-01", "item": LINE, "necessity": "required"},
            "supplier": {"slot": "municipality", "identity": city()}
        }]),
        "{frontier}"
    );
    assert_eq!(step_status(&frontier, SUBMIT), "blocked", "{frontier}");
    let grouped = frontier["groups"]
        .as_array()
        .unwrap_or_else(|| panic!("groups: {frontier}"))
        .iter()
        .find(|group| group["supplier"] == json!({"slot": "municipality", "identity": city()}))
        .unwrap_or_else(|| panic!("municipality group: {frontier}"))["items"]
        .clone();
    assert!(
        grouped.as_array().is_some_and(|items| items
            .iter()
            .any(|item| item["kind"] == "act_blocked" && item["step"] == SUBMIT)),
        "the held-back submission sits under the municipality: {frontier}"
    );

    store
        .record(&operation, json!([document("zc-1", CERTIFICATE)]))
        .await;
    let frontier = store.frontier(&operation).await;
    assert!(
        of_step(&frontier, "act_blocked", SUBMIT).is_empty(),
        "{frontier}"
    );
    assert_eq!(
        of_step(&frontier, "act_owed", SUBMIT).len(),
        1,
        "{frontier}"
    );
    assert_eq!(step_status(&frontier, SUBMIT), "owed", "{frontier}");
}

/// Filling acts on the application too, but does not hand in its documents: it is owed while
/// the certificate is missing.
#[tokio::test]
async fn filling_is_owed_while_the_certificate_is_missing() {
    let store = Store::new().await;
    let operation = store.permit().await;
    let frontier = store.frontier(&operation).await;
    assert_eq!(missing(&frontier).len(), 1, "{frontier}");
    let owed = of_step(&frontier, "act_owed", FILL);
    assert_eq!(owed.len(), 1, "{frontier}");
    assert!(owed[0].get("documents_unmet").is_none(), "{frontier}");
}

/// A hold is not a refusal: the submission recorded while the certificate is missing is kept,
/// and the step is done.
#[tokio::test]
async fn a_submission_recorded_while_held_back_is_kept_and_counts() {
    let store = Store::new().await;
    let operation = store.permit().await;
    store
        .record(
            &operation,
            json!([
                act("fill-1", FILL),
                act("certificate-1", ISSUE_CERTIFICATE),
                act("submit-1", SUBMIT)
            ]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    assert_eq!(step_status(&frontier, SUBMIT), "done", "{frontier}");
    assert!(
        of_step(&frontier, "act_blocked", SUBMIT).is_empty(),
        "{frontier}"
    );
    assert_eq!(
        of_step(&frontier, "act_owed", "issue-permit").len(),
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

    let refused = store
        .refused_define(json!({
            "step_types": [{"id": "stamp", "version": 1, "by": "municipality"}],
            "operation_types": [{
                "id": "stamped",
                "version": 1,
                "slots": [{"name": "municipality"}],
                "steps": [
                    {"name": "stamp", "step_type": {"id": "stamp", "version": 1}, "documents_required": true},
                    {"name": "issue", "by": "municipality", "after": ["stamp"], "outcome": true}
                ]
            }]
        }))
        .await;
    assert!(refused.contains("pinned_step_shape"), "{refused}");
    assert!(refused.contains("documents_required"), "{refused}");
}

/// `documents_required` reads the requiring lines of the step's document type, so a step
/// without one is refused, standing alone or given inside a type, and nothing is published.
#[tokio::test]
async fn documents_required_needs_a_document_type() {
    let store = Store::new().await;
    let alone = store
        .refused_define(json!({"step_types": [
            {"id": "hand-in", "version": 1, "by": "applicant", "documents_required": true}
        ]}))
        .await;
    assert!(alone.contains("invalid_document"), "{alone}");
    assert!(alone.contains("documents_required"), "{alone}");

    let mut in_type = permit_type();
    in_type["id"] = json!("permit-no-type");
    in_type["steps"][2]
        .as_object_mut()
        .expect("submit step")
        .remove("document_type");
    let refused = store
        .refused_define(json!({"operation_types": [in_type]}))
        .await;
    assert!(refused.contains("invalid_document"), "{refused}");
    assert!(refused.contains(SUBMIT), "{refused}");

    let published = store
        .define(json!({"step_types": [
            {"id": "hand-in", "version": 1, "by": "applicant", "document_type": APPLICATION}
        ]}))
        .await;
    assert_eq!(
        published["step_types_published"][0]["id"], "hand-in",
        "the refused step type was not written: {published}"
    );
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
        let step = step.as_object_mut().expect("step");
        step.remove("document_type");
        step.remove("documents_required");
    }
    let refused = store
        .refused_define(json!({"operation_types": [no_documents]}))
        .await;
    assert!(
        refused.contains("is published with a different definition"),
        "document_type is in the bytes: {refused}"
    );

    let mut not_required = permit_type();
    not_required["steps"][2]["documents_required"] = json!(false);
    let refused = store
        .refused_define(json!({"operation_types": [not_required]}))
        .await;
    assert!(
        refused.contains("is published with a different definition"),
        "documents_required is in the bytes when true: {refused}"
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

const SURVEY: &str = "parcel-survey";
const SURVEY_LINE: &str = "Survey of the parcel";
const PROOF: &str = "parcel proof";

/// A second document a surveyor issues, which can stand in for the certificate.
fn survey_form() -> Value {
    json!({
        "form_id": "PS-1",
        "revision": "2030-01",
        "title": "Parcel survey",
        "source": {"url": "https://forms.example/PS-1.pdf", "sha256": "4".repeat(64)},
        "document_type": {"id": SURVEY, "name": "Parcel survey", "origin": "third_party", "issuer_class": "surveyor"},
        "subjects": [{"id": "holder", "kind": "party", "role": "holder"}],
        "fields": fields(),
        "items": [{"label": "Parcel", "page": 1, "order": 1, "item_kind": "text",
            "relation": "states", "about": "holder", "field": "parcel number"}]
    })
}

/// A requiring line of the application, with `extra` (its necessity and group) added.
fn requiring_line(label: &str, order: u32, document_type: &str, extra: Value) -> Value {
    let mut line = json!({"label": label, "page": 1, "order": order, "item_kind": "attachment",
        "relation": "requires", "filled_by": "applicant", "document_type": document_type});
    for (key, value) in extra.as_object().expect("extra fields") {
        line[key] = value.clone();
    }
    line
}

/// The application with its requiring line replaced by `lines`.
fn application_requiring(lines: Value) -> Value {
    let mut form = application_form();
    let items = form["items"].as_array_mut().expect("items");
    items.truncate(1);
    items.extend(lines.as_array().expect("lines").iter().cloned());
    form
}

impl Store {
    /// A store with the certificate, the survey and `application` loaded and the permit type
    /// defined.
    async fn with_application(application: Value) -> Self {
        let store = Self::empty();
        for document in [certificate_form(), survey_form(), application] {
            let loaded = store
                .call(author(), "forms.load", json!({"document": document}))
                .await;
            assert_eq!(loaded["loaded"], true, "{loaded}");
        }
        store
            .define(json!({"operation_types": [permit_type()]}))
            .await;
        store
    }
}

/// An optional requiring line owes no document: `forms.check` opens a line only when its
/// necessity is required, at_least_one_row or one_of, and the frontier reads it the same way.
#[tokio::test]
async fn an_optional_requiring_line_owes_no_document() {
    let store = Store::with_application(application_requiring(json!([requiring_line(
        LINE,
        2,
        CERTIFICATE,
        json!({"necessity": "optional"})
    )])))
    .await;
    let operation = store.permit().await;
    store.record(&operation, json!([act("fill-1", FILL)])).await;
    let frontier = store.frontier(&operation).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
}

/// The application takes the certificate or the survey: two one_of lines in one group.
async fn either_proof() -> Store {
    Store::with_application(application_requiring(json!([
        requiring_line(
            LINE,
            2,
            CERTIFICATE,
            json!({"necessity": "one_of", "group": PROOF})
        ),
        requiring_line(
            SURVEY_LINE,
            3,
            SURVEY,
            json!({"necessity": "one_of", "group": PROOF})
        )
    ])))
    .await
}

/// With no document of a one_of group held, the group is one item naming its lines as members
/// in printed order: the certificate's line is printed first and sorts second by label. The
/// owed issue act is carried on the certificate's member entry (ADR-222 A13.2).
#[tokio::test]
async fn an_unmet_one_of_group_is_one_item_naming_its_lines() {
    let store = either_proof().await;
    let open = store.permit().await;
    store.record(&open, json!([act("fill-1", FILL)])).await;
    let frontier = store.frontier(&open).await;
    let listed = missing(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    let item = &listed[0];
    assert_eq!(item["line"]["necessity"], "one_of", "{item}");
    assert_eq!(item["line"]["group"], PROOF, "{item}");
    assert_eq!(
        member_items(item),
        [json!(LINE), json!(SURVEY_LINE)],
        "{item}"
    );
    assert_eq!(item["document_type"], CERTIFICATE, "{item}");
    assert_eq!(item["line"]["item"], LINE, "{item}");
    let members = &item["line"]["members"];
    assert_eq!(
        members[0]["supplier"],
        json!({"slot": "municipality", "identity": city()}),
        "{item}"
    );
    assert_eq!(
        members[1]["supplier"],
        json!({"issuer_class": "surveyor"}),
        "{item}"
    );
    assert_eq!(
        members[0]["issued_by_step"]["step"], ISSUE_CERTIFICATE,
        "{item}"
    );
    assert!(members[1].get("issued_by_step").is_none(), "{item}");
    assert!(
        of_step(&frontier, "act_owed", ISSUE_CERTIFICATE).is_empty(),
        "{frontier}"
    );
}

/// A one_of group owes one document: a document for either line meets the whole group.
#[tokio::test]
async fn a_one_of_group_is_met_by_a_document_for_any_of_its_lines() {
    let store = either_proof().await;
    let met = store.permit().await;
    store
        .record(
            &met,
            json!([act("fill-1", FILL), document("zc-1", CERTIFICATE)]),
        )
        .await;
    let frontier = store.frontier(&met).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
}

/// Records with the application filled and the certificate's issue act done, so only a
/// missing document can hold the submission back.
fn filled_and_issued() -> Value {
    json!([act("fill-1", FILL), act("certificate-1", ISSUE_CERTIFICATE)])
}

/// An optional line gives no `document_missing`, so it holds nothing back (A9.2).
#[tokio::test]
async fn an_optional_requiring_line_holds_no_submission_back() {
    let store = Store::with_application(application_requiring(json!([requiring_line(
        LINE,
        2,
        CERTIFICATE,
        json!({"necessity": "optional"})
    )])))
    .await;
    let operation = store.permit().await;
    store.record(&operation, filled_and_issued()).await;
    let frontier = store.frontier(&operation).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
    assert_eq!(
        of_step(&frontier, "act_owed", SUBMIT).len(),
        1,
        "{frontier}"
    );
}

/// An unmet one_of group holds the submission back with one entry for the group, naming both
/// lines, and a document for either line releases it.
#[tokio::test]
async fn an_unmet_one_of_group_holds_submission_back_until_either_document() {
    let store = either_proof().await;
    let operation = store.permit().await;
    store.record(&operation, filled_and_issued()).await;
    let frontier = store.frontier(&operation).await;
    let blocked = of_step(&frontier, "act_blocked", SUBMIT);
    assert_eq!(blocked.len(), 1, "{frontier}");
    let unmet = blocked[0]["documents_unmet"]
        .as_array()
        .unwrap_or_else(|| panic!("documents_unmet: {frontier}"));
    assert_eq!(unmet.len(), 1, "{frontier}");
    assert_eq!(unmet[0]["line"]["group"], PROOF, "{frontier}");
    assert_eq!(
        member_items(&unmet[0]),
        [json!(LINE), json!(SURVEY_LINE)],
        "{frontier}"
    );

    store
        .record(&operation, json!([document("survey-1", SURVEY)]))
        .await;
    let frontier = store.frontier(&operation).await;
    assert!(
        of_step(&frontier, "act_blocked", SUBMIT).is_empty(),
        "{frontier}"
    );
    assert_eq!(
        of_step(&frontier, "act_owed", SUBMIT).len(),
        1,
        "{frontier}"
    );
}

/// Two required lines with different suppliers: two entries, and grouped by supplier the
/// held-back submission sits under both.
#[tokio::test]
async fn two_unmet_lines_put_the_submission_under_both_suppliers() {
    let store = Store::with_application(application_requiring(json!([
        requiring_line(LINE, 2, CERTIFICATE, json!({"necessity": "required"})),
        requiring_line(SURVEY_LINE, 3, SURVEY, json!({"necessity": "required"}))
    ])))
    .await;
    let operation = store.permit().await;
    store.record(&operation, filled_and_issued()).await;
    let frontier = store.frontier(&operation).await;
    let blocked = of_step(&frontier, "act_blocked", SUBMIT);
    assert_eq!(blocked.len(), 1, "{frontier}");
    let mut suppliers: Vec<Value> = blocked[0]["documents_unmet"]
        .as_array()
        .unwrap_or_else(|| panic!("documents_unmet: {frontier}"))
        .iter()
        .map(|entry| entry["supplier"].clone())
        .collect();
    let municipality = json!({"slot": "municipality", "identity": city()});
    let surveyor = json!({"issuer_class": "surveyor"});
    suppliers.sort_by_key(|supplier| supplier.to_string());
    let mut expected = vec![municipality.clone(), surveyor.clone()];
    expected.sort_by_key(|supplier| supplier.to_string());
    assert_eq!(suppliers, expected, "{frontier}");
    for supplier in [municipality, surveyor] {
        let group = frontier["groups"]
            .as_array()
            .unwrap_or_else(|| panic!("groups: {frontier}"))
            .iter()
            .find(|group| group["supplier"] == supplier)
            .unwrap_or_else(|| panic!("group {supplier}: {frontier}"));
        assert!(
            group["items"].as_array().is_some_and(|items| items
                .iter()
                .any(|item| item["kind"] == "act_blocked" && item["step"] == SUBMIT)),
            "submission under {supplier}: {frontier}"
        );
    }
}

/// A document type the frontier must read that the forms pack no longer returns is refused, as
/// record refuses it, and is never read as a type that requires nothing.
#[tokio::test]
async fn the_frontier_refuses_a_document_type_the_forms_pack_no_longer_returns() {
    let store = Store::new().await;
    let operation = store.permit().await;
    store.record(&operation, json!([act("fill-1", FILL)])).await;
    let before = store.frontier(&operation).await;
    assert_eq!(missing(&before).len(), 1, "{before}");

    let node = store
        .call(
            author(),
            "forms.neighbourhood",
            json!({"node": format!("document_type:{APPLICATION}")}),
        )
        .await;
    let id = node["node"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("document type id: {node}"))
        .to_owned();
    store
        .call(author(), "delete", json!({"id": id, "kind": "entity"}))
        .await;
    let refused = store
        .refused(
            office(),
            "operation.frontier",
            json!({"operation": operation}),
        )
        .await;
    assert!(refused.contains("unknown_document_type"), "{refused}");
    assert!(refused.contains(APPLICATION), "{refused}");
}

fn applicant() -> Value {
    json!({"kind": "person", "key": "a1"})
}

/// The `unattested` entry of a record at `sequence` naming `issuer`, recorded by the office.
fn unattested(sequence: i64, issuer: Value) -> Value {
    json!({"sequence": sequence, "issued_by": issuer, "recorded_by": OFFICE})
}

/// A certificate that names the applicant as its issuer does not meet the line: the line stays
/// missing with the record listed as unattested, and the submission stays held back. One that
/// names the bound municipality meets it (ADR-222 A11.3).
#[tokio::test]
async fn a_certificate_issued_by_the_applicant_leaves_the_line_missing_and_unattested() {
    let store = Store::new().await;
    let operation = store.permit().await;
    store
        .record(
            &operation,
            json!([
                act("fill-1", FILL),
                act("certificate-1", ISSUE_CERTIFICATE),
                issued("zc-1", CERTIFICATE, Some(applicant()))
            ]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    let listed = missing(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    assert_eq!(
        listed[0]["unattested"],
        json!([unattested(5, applicant())]),
        "{frontier}"
    );
    let blocked = of_step(&frontier, "act_blocked", SUBMIT);
    assert_eq!(blocked.len(), 1, "{frontier}");
    assert_eq!(
        blocked[0]["documents_unmet"][0]["document_type"], CERTIFICATE,
        "{frontier}"
    );
    assert!(
        blocked[0]["documents_unmet"][0].get("unattested").is_none(),
        "{frontier}"
    );

    store
        .record(
            &operation,
            json!([issued("zc-2", CERTIFICATE, Some(city()))]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
    assert!(
        of_step(&frontier, "act_blocked", SUBMIT).is_empty(),
        "{frontier}"
    );
    assert_eq!(
        of_step(&frontier, "act_owed", SUBMIT).len(),
        1,
        "{frontier}"
    );
}

#[tokio::test]
async fn a_certificate_naming_no_issuer_is_unattested_with_issued_by_null() {
    let store = Store::new().await;
    let operation = store.permit().await;
    store
        .record(
            &operation,
            json!([act("fill-1", FILL), issued("zc-1", CERTIFICATE, None)]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    let listed = missing(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    assert_eq!(
        listed[0]["unattested"],
        json!([unattested(4, Value::Null)]),
        "{frontier}"
    );
}

/// While the municipality slot is unbound, a certificate naming the city meets nothing; binding
/// the slot to the city then meets the line with no further record.
#[tokio::test]
async fn a_certificate_meets_the_line_once_its_issuer_is_bound_to_the_slot() {
    let store = Store::new().await;
    let operation = store
        .open("permit", json!({"applicant": applicant()}))
        .await;
    store
        .record(
            &operation,
            json!([
                act("fill-1", FILL),
                issued("zc-1", CERTIFICATE, Some(city()))
            ]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    let listed = missing(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    assert_eq!(frontier["issuer_unmapped"], json!([]), "{frontier}");
    assert_eq!(
        listed[0]["supplier"],
        json!({"slot": "municipality"}),
        "{frontier}"
    );
    assert_eq!(
        listed[0]["unattested"],
        json!([unattested(3, city())]),
        "{frontier}"
    );

    store
        .call(
            office(),
            "operation.bind",
            json!({"operation": operation, "slot": "municipality", "identity": city()}),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
    assert_eq!(frontier["issuer_unmapped"], json!([]), "{frontier}");
}

/// A repeating issuer slot: a certificate naming any identity bound to it meets the line.
#[tokio::test]
async fn a_certificate_from_the_second_of_two_bound_issuers_meets_the_line() {
    let store = Store::new().await;
    let mut shared = permit_type();
    shared["id"] = json!("permit-shared");
    shared["slots"][1] =
        json!({"name": "municipality", "issuer_classes": ["municipality"], "repeats": true});
    store.define(json!({"operation_types": [shared]})).await;
    let county = json!({"kind": "office", "key": "county"});
    let operation = store
        .open(
            "permit-shared",
            json!({"applicant": applicant(), "municipality": [city(), county.clone()]}),
        )
        .await;
    store.record(&operation, json!([act("fill-1", FILL)])).await;
    let frontier = store.frontier(&operation).await;
    assert_eq!(missing(&frontier).len(), 1, "{frontier}");

    store
        .record(
            &operation,
            json!([issued("zc-1", CERTIFICATE, Some(county))]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
}

/// A document type with no issuer class, and a class no slot of the type holds: any record of
/// the type meets the line, whoever it names.
#[tokio::test]
async fn without_an_issuer_slot_any_record_of_the_type_meets_the_line() {
    let site_plan = json!({
        "form_id": "SP-1",
        "revision": "2030-01",
        "title": "Site plan",
        "source": {"url": "https://forms.example/SP-1.pdf", "sha256": "5".repeat(64)},
        "document_type": {"id": "site-plan", "name": "Site plan", "origin": "applicant"},
        "subjects": [{"id": "holder", "kind": "party", "role": "holder"}],
        "terms": {"kinds": ["party"], "roles": ["holder"]},
        "fields": fields(),
        "items": [{"label": "Parcel", "page": 1, "order": 1, "item_kind": "text",
            "relation": "states", "about": "holder", "field": "parcel number"}]
    });
    let store = Store::empty();
    let application = application_requiring(json!([
        requiring_line(
            "Site plan",
            2,
            "site-plan",
            json!({"necessity": "required"})
        ),
        requiring_line(SURVEY_LINE, 3, SURVEY, json!({"necessity": "required"}))
    ]));
    for form in [certificate_form(), survey_form(), site_plan, application] {
        let loaded = store
            .call(author(), "forms.load", json!({"document": form}))
            .await;
        assert_eq!(loaded["loaded"], true, "{loaded}");
    }
    store
        .define(json!({"operation_types": [permit_type()]}))
        .await;
    let operation = store.permit().await;
    store.record(&operation, json!([act("fill-1", FILL)])).await;
    let absent = store.frontier(&operation).await;
    assert_eq!(missing(&absent).len(), 2, "{absent}");
    let unmapped = absent["issuer_unmapped"]
        .as_array()
        .expect("issuer_unmapped");
    assert_eq!(unmapped.len(), 1, "{absent}");
    assert_eq!(unmapped[0]["issuer_class"], "surveyor", "{absent}");
    assert_eq!(unmapped[0]["document_type"], SURVEY, "{absent}");
    assert_eq!(unmapped[0]["form"], "BP-1", "{absent}");
    assert_eq!(unmapped[0]["revision"], "2030-01", "{absent}");
    assert!(
        unmapped[0]["line"]
            .as_str()
            .is_some_and(|line| !line.is_empty()),
        "{absent}"
    );
    store
        .record(
            &operation,
            json!([
                issued("plan-1", "site-plan", Some(applicant())),
                issued("survey-1", SURVEY, None)
            ]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
    // The site plan has no issuer class, and a met survey is still reported as unchecked.
    assert_eq!(
        frontier["issuer_unmapped"], absent["issuer_unmapped"],
        "{frontier}"
    );
}

/// A36.1: each asked, unmapped one_of member is reported even if the group is met.
#[tokio::test]
async fn unmapped_issuer_classes_are_reported_per_one_of_member_when_met_or_missing() {
    let store = either_proof().await;
    let mut without_issuers = permit_type();
    without_issuers["id"] = json!("permit-without-issuers");
    without_issuers["slots"][1]
        .as_object_mut()
        .unwrap()
        .remove("issuer_classes");
    store
        .define(json!({"operation_types":[without_issuers]}))
        .await;
    let operation = store.open("permit-without-issuers", bound()).await;
    store.record(&operation, json!([act("fill-1", FILL)])).await;

    let missing_group = store.frontier(&operation).await;
    assert_eq!(missing(&missing_group).len(), 1, "{missing_group}");
    let entries = missing_group["issuer_unmapped"]
        .as_array()
        .expect("issuer_unmapped");
    assert_eq!(entries.len(), 2, "{missing_group}");
    // forms.check reads the survey label before the zoning label, irrespective of print order.
    assert_eq!(entries[0]["document_type"], SURVEY, "{missing_group}");
    assert_eq!(entries[0]["issuer_class"], "surveyor", "{missing_group}");
    assert_eq!(entries[1]["document_type"], CERTIFICATE, "{missing_group}");
    assert_eq!(
        entries[1]["issuer_class"], "municipality",
        "{missing_group}"
    );
    for entry in entries {
        assert_eq!(entry["form"], "BP-1", "{missing_group}");
        assert_eq!(entry["revision"], "2030-01", "{missing_group}");
        assert_eq!(entry["group"], PROOF, "{missing_group}");
        assert!(
            entry["line"].as_str().is_some_and(|line| !line.is_empty()),
            "{missing_group}"
        );
    }
    assert_ne!(entries[0]["line"], entries[1]["line"], "{missing_group}");

    store
        .record(
            &operation,
            json!([issued("zc-1", CERTIFICATE, Some(applicant()))]),
        )
        .await;
    let met_group = store.frontier(&operation).await;
    assert!(missing(&met_group).is_empty(), "{met_group}");
    assert_eq!(
        met_group["issuer_unmapped"], missing_group["issuer_unmapped"],
        "{met_group}"
    );
}

/// A one_of group is met only by a member that is met: a certificate naming the applicant
/// leaves the group's one item, which lists the certificate as unattested.
#[tokio::test]
async fn a_one_of_group_is_not_met_through_an_unattested_record() {
    let store = either_proof().await;
    let operation = store.permit().await;
    store
        .record(
            &operation,
            json!([
                act("fill-1", FILL),
                issued("zc-1", CERTIFICATE, Some(applicant()))
            ]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    let listed = missing(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    assert_eq!(
        listed[0]["unattested"],
        json!([unattested(4, applicant())]),
        "{frontier}"
    );

    store
        .record(&operation, json!([document("survey-1", SURVEY)]))
        .await;
    let frontier = store.frontier(&operation).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
}

// ADR-222 Amendment 13, on a lease application: a site photograph, which is optional, and a
// title deed or a lease agreement, one `one_of` group whose deed line is printed first and sorts
// second by label. The deed's subject is the owner; the lease's and the photograph's is the
// landlord, whose slot holds the lease's issuer class. A second form of the application's type,
// loaded without subjects, requires a site plan and states no necessity.

const LEASE_APPLICATION: &str = "lease-application";
const PHOTO: &str = "site-photograph";
const DEED: &str = "title-deed";
const LEASE: &str = "lease-agreement";
const SITE_PLAN: &str = "site-plan";
const DEED_LINE: &str = "Title deed";
const LEASE_LINE: &str = "Lease agreement";
const TENURE: &str = "tenure";
const TENANT: &str = "applicant is a tenant";
const FILL_LEASE: &str = "fill-lease-application";
const SUBMIT_LEASE: &str = "submit-lease-application";

/// A form for a document type, with its issuer class when it has one.
fn held_form(
    form_id: &str,
    digit: &str,
    id: &str,
    name: &str,
    issuer_class: Option<&str>,
) -> Value {
    let mut form = json!({
        "form_id": form_id,
        "revision": "2030-01",
        "title": name,
        "source": {"url": format!("https://forms.example/{form_id}.pdf"), "sha256": digit.repeat(64)},
        "document_type": {"id": id, "name": name, "origin": "applicant"},
        "subjects": [{"id": "holder", "kind": "party", "role": "holder"}],
        "fields": fields(),
        "items": [{"label": "Parcel", "page": 1, "order": 1, "item_kind": "text",
            "relation": "states", "about": "holder", "field": "parcel number"}]
    });
    if let Some(class) = issuer_class {
        form["document_type"]["origin"] = json!("third_party");
        form["document_type"]["issuer_class"] = json!(class);
    }
    form
}

fn lease_application_type() -> Value {
    json!({"id": LEASE_APPLICATION, "name": "Lease application", "origin": "applicant"})
}

/// The lease application. With `rule`, the lease line sits in a section the form asks only of a
/// tenant, so with no answer its rules leave the line out.
fn lease_application(rule: bool) -> Value {
    let mut form = json!({
        "form_id": "LA-1",
        "revision": "2030-01",
        "title": "Lease application",
        "source": {"url": "https://forms.example/LA-1.pdf", "sha256": "a".repeat(64)},
        "document_type": lease_application_type(),
        "subjects": [
            {"id": "applicant", "kind": "party", "role": "applicant"},
            {"id": "owner", "kind": "party", "role": "owner"},
            {"id": "landlord", "kind": "party", "role": "landlord"}
        ],
        "fields": fields(),
        "items": [
            {"label": "Parcel number", "page": 1, "order": 1, "item_kind": "text",
                "filled_by": "applicant", "about": "applicant", "field": "parcel number"},
            requiring_line("Photograph of the site", 2, PHOTO,
                json!({"necessity": "optional", "about": "landlord"})),
            requiring_line(DEED_LINE, 3, DEED,
                json!({"necessity": "one_of", "group": TENURE, "about": "owner"})),
            requiring_line(LEASE_LINE, 4, LEASE,
                json!({"necessity": "one_of", "group": TENURE, "about": "landlord"}))
        ]
    });
    if rule {
        form["fields"].as_array_mut().expect("fields").push(json!({
            "name": TENANT,
            "definition": "Whether the applicant rents the site.",
            "value_type": "choice",
            "exclusive": true,
            "values": [
                {"name": "yes", "definition": "The applicant rents the site."},
                {"name": "no", "definition": "The applicant does not rent the site."}
            ]
        }));
        let items = form["items"].as_array_mut().expect("items");
        items[3]["order"] = json!(6);
        items[3]["section"] = json!("Tenancy");
        items.push(
            json!({"label": "Applicant is a tenant", "page": 1, "order": 5,
            "item_kind": "choice", "filled_by": "applicant", "about": "applicant",
            "field": TENANT, "necessity": "required"}),
        );
        form["sections"] = json!([{"label": "Tenancy", "order": 5}]);
        form["rules"] = json!([{
            "text": "If the applicant is a tenant, complete Tenancy",
            "page": 1,
            "depends_on": [{"field": TENANT, "value": "yes"}],
            "enables": [{"section": "Tenancy"}]
        }]);
    }
    form
}

/// A second form of the application's type, loaded without subjects: its site plan line states
/// no necessity, which `forms.load` keeps on such a form.
fn lease_annex() -> Value {
    json!({
        "form_id": "LA-2",
        "revision": "2030-01",
        "title": "Lease application annex",
        "source": {"url": "https://forms.example/LA-2.pdf", "sha256": "b".repeat(64)},
        "document_type": lease_application_type(),
        "fields": fields(),
        "items": [{"label": "Site plan", "page": 1, "order": 1, "item_kind": "attachment",
            "relation": "requires", "filled_by": "applicant", "document_type": SITE_PLAN}]
    })
}

/// The applicant fills the application and submits it with the documents it requires, then the
/// council grants the lease permit.
fn lease_type() -> Value {
    json!({
        "id": "lease",
        "version": 1,
        "slots": [
            {"name": "applicant", "kind": "party", "role": "applicant"},
            {"name": "owner", "kind": "party", "role": "owner"},
            {"name": "landlord", "kind": "party", "role": "landlord", "issuer_classes": ["landlord"]},
            {"name": "council"}
        ],
        "steps": [
            {"name": FILL_LEASE, "by": "applicant", "act": "fill", "document_type": LEASE_APPLICATION},
            {"name": SUBMIT_LEASE, "by": "applicant", "act": "submit", "after": [FILL_LEASE], "document_type": LEASE_APPLICATION, "documents_required": true},
            {"name": "grant-lease-permit", "by": "council", "act": "issue", "after": [SUBMIT_LEASE], "outcome": true}
        ]
    })
}

fn owner() -> Value {
    json!({"kind": "person", "key": "o1"})
}

fn landlord() -> Value {
    json!({"kind": "person", "key": "l1"})
}

fn deed_supplier() -> Value {
    json!({"issuer_class": "land-registry"})
}

fn landlord_supplier() -> Value {
    json!({"slot": "landlord", "identity": landlord()})
}

impl Store {
    /// A store with the lease's document types and both forms of its application loaded and the
    /// lease type defined.
    async fn lease(rule: bool) -> Self {
        let store = Self::empty();
        let mut deed = held_form("TD-1", "6", DEED, "Title deed", Some("land-registry"));
        deed["terms"] =
            json!({"kinds": ["party"], "roles": ["holder", "applicant", "owner", "landlord"]});
        for document in [
            deed,
            held_form("LE-1", "7", LEASE, "Lease agreement", Some("landlord")),
            held_form("PH-1", "8", PHOTO, "Site photograph", None),
            held_form("SP-1", "9", SITE_PLAN, "Site plan", None),
            lease_application(rule),
            lease_annex(),
        ] {
            let loaded = store
                .call(author(), "forms.load", json!({"document": document}))
                .await;
            assert_eq!(loaded["loaded"], true, "{loaded}");
        }
        store
            .define(json!({"operation_types": [lease_type()]}))
            .await;
        store
    }

    /// A lease with every slot bound but `unbound`, and the application filled.
    async fn filled_lease(&self, unbound: &[&str]) -> String {
        let mut bindings = json!({"applicant": applicant(), "owner": owner(),
            "landlord": landlord(), "council": city()});
        for slot in unbound {
            bindings.as_object_mut().expect("bindings").remove(*slot);
        }
        let operation = self.open("lease", bindings).await;
        self.record(&operation, json!([act("fill-1", FILL_LEASE)]))
            .await;
        operation
    }
}

/// The `document_missing` items of the tenure group.
fn tenure_items(frontier: &Value) -> Vec<Value> {
    missing(frontier)
        .into_iter()
        .filter(|item| item["line"]["group"] == TENURE)
        .collect()
}

/// The labels of the lines a group's item or `documents_unmet` entry names as members.
fn member_items(owed: &Value) -> Vec<Value> {
    owed["line"]["members"]
        .as_array()
        .unwrap_or_else(|| panic!("members: {owed}"))
        .iter()
        .map(|member| member["item"].clone())
        .collect()
}

/// A13.1: the site plan line, which states no necessity, and the optional photograph line give
/// no item and hold nothing back, and are counted apart in `lines_not_owed`; a record of each
/// type takes its count away.
#[tokio::test]
async fn lines_that_owe_no_document_are_counted_apart_until_a_record_meets_them() {
    let store = Store::lease(false).await;
    let operation = store.filled_lease(&[]).await;
    let frontier = store.frontier(&operation).await;
    let listed = missing(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    assert_eq!(listed[0]["line"]["group"], TENURE, "{frontier}");
    assert_eq!(
        frontier["lines_not_owed"],
        json!({"optional": 1, "no_necessity": 1}),
        "{frontier}"
    );
    let blocked = of_step(&frontier, "act_blocked", SUBMIT_LEASE);
    assert_eq!(blocked.len(), 1, "{frontier}");
    assert_eq!(
        blocked[0]["documents_unmet"].as_array().map(Vec::len),
        Some(1),
        "{frontier}"
    );
    assert_eq!(
        blocked[0]["documents_unmet"][0]["line"]["group"], TENURE,
        "{frontier}"
    );

    store
        .record(
            &operation,
            json!([
                issued("photo-1", PHOTO, None),
                issued("plan-1", SITE_PLAN, None)
            ]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    assert_eq!(missing(&frontier).len(), 1, "{frontier}");
    assert_eq!(
        frontier["lines_not_owed"],
        json!({"optional": 0, "no_necessity": 0}),
        "{frontier}"
    );
}

/// A13.1: an optional line whose subject sits on an unbound required slot is counted as
/// optional, since binding the slot would not make it owed, while the lease line on that slot
/// waits.
#[tokio::test]
async fn an_optional_line_on_an_unbound_slot_is_counted_as_optional() {
    let store = Store::lease(false).await;
    let operation = store.filled_lease(&["landlord"]).await;
    let frontier = store.frontier(&operation).await;
    assert_eq!(frontier["lines_not_owed"]["optional"], 1, "{frontier}");
    assert_eq!(frontier["lines_waiting"]["slot_unbound"], 1, "{frontier}");
}

/// A13.2: the group with no document is one item naming both lines in printed order, the deed
/// first though it sorts second by label, and taking its type, line and supplier from the deed.
/// It names the submission once in `steps`, and the held-back submission has one entry for it.
#[tokio::test]
async fn an_unmet_group_is_one_item_with_its_members_in_printed_order() {
    let store = Store::lease(false).await;
    let operation = store.filled_lease(&[]).await;
    let frontier = store.frontier(&operation).await;
    let listed = tenure_items(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    let item = &listed[0];
    assert_eq!(item["line"]["necessity"], "one_of", "{item}");
    assert_eq!(
        item["line"]["members"],
        json!([
            {"item": DEED_LINE, "document_type": DEED, "supplier": deed_supplier()},
            {"item": LEASE_LINE, "document_type": LEASE, "supplier": landlord_supplier()}
        ]),
        "{item}"
    );
    assert_eq!(item["document_type"], DEED, "{item}");
    assert_eq!(item["line"]["item"], DEED_LINE, "{item}");
    assert_eq!(item["supplier"], deed_supplier(), "{item}");
    assert_eq!(item["steps"], json!([SUBMIT_LEASE]), "{item}");
    let blocked = of_step(&frontier, "act_blocked", SUBMIT_LEASE);
    assert_eq!(blocked.len(), 1, "{frontier}");
    assert_eq!(
        blocked[0]["documents_unmet"],
        json!([{"document_type": DEED, "line": item["line"].clone(), "supplier": deed_supplier()}]),
        "{frontier}"
    );
}

/// A13.2: a lease from the bound landlord meets the group, so its item and the submission's
/// entry go and no item is given for the deed.
#[tokio::test]
async fn a_record_of_either_member_meets_the_group() {
    let store = Store::lease(false).await;
    let operation = store.filled_lease(&[]).await;
    store
        .record(
            &operation,
            json!([issued("lease-1", LEASE, Some(landlord()))]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
    assert!(
        of_step(&frontier, "act_blocked", SUBMIT_LEASE).is_empty(),
        "{frontier}"
    );
    assert_eq!(
        of_step(&frontier, "act_owed", SUBMIT_LEASE).len(),
        1,
        "{frontier}"
    );
}

/// A13.2 and A11.3: a lease naming the applicant as its issuer meets no member, so the group's
/// item stays and lists it as unattested.
#[tokio::test]
async fn an_unattested_lease_leaves_the_group_item_listing_it() {
    let store = Store::lease(false).await;
    let operation = store.filled_lease(&[]).await;
    store
        .record(
            &operation,
            json!([issued("lease-1", LEASE, Some(applicant()))]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    let listed = tenure_items(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    let unattested = listed[0]["unattested"]
        .as_array()
        .unwrap_or_else(|| panic!("unattested: {frontier}"));
    assert_eq!(unattested.len(), 1, "{frontier}");
    assert_eq!(unattested[0]["issued_by"], applicant(), "{frontier}");
    assert_eq!(unattested[0]["recorded_by"], OFFICE, "{frontier}");
}

/// A13.2: grouped by supplier, the group's one item, and the submission it holds back, sit once
/// under the deed's issuer class and once under the landlord.
#[tokio::test]
async fn grouped_by_supplier_the_group_sits_once_under_each_member_supplier() {
    let store = Store::lease(false).await;
    let operation = store.filled_lease(&[]).await;
    let frontier = store
        .call(
            office(),
            "operation.frontier",
            json!({"operation": operation, "group_by": "supplier"}),
        )
        .await;
    assert_eq!(missing(&frontier).len(), 1, "{frontier}");
    for supplier in [deed_supplier(), landlord_supplier()] {
        let group = frontier["groups"]
            .as_array()
            .unwrap_or_else(|| panic!("groups: {frontier}"))
            .iter()
            .find(|group| group["supplier"] == supplier)
            .unwrap_or_else(|| panic!("group {supplier}: {frontier}"));
        let items = group["items"]
            .as_array()
            .unwrap_or_else(|| panic!("items under {supplier}: {frontier}"));
        let owed = items
            .iter()
            .filter(|item| item["kind"] == "document_missing" && item["line"]["group"] == TENURE)
            .count();
        assert_eq!(owed, 1, "{supplier}: {frontier}");
        let held = items
            .iter()
            .filter(|item| item["kind"] == "act_blocked" && item["step"] == SUBMIT_LEASE)
            .count();
        assert_eq!(held, 1, "{supplier}: {frontier}");
    }
}

/// A13.2: a member the form's rules leave out is counted under `rule` and is no member, so the
/// deed alone gives the item; a lease recorded then meets nothing and is not listed.
#[tokio::test]
async fn a_member_the_rules_leave_out_is_no_member_and_its_record_meets_nothing() {
    let store = Store::lease(true).await;
    let operation = store.filled_lease(&[]).await;
    let frontier = store.frontier(&operation).await;
    let listed = tenure_items(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    assert_eq!(member_items(&listed[0]), [json!(DEED_LINE)], "{frontier}");
    assert_eq!(frontier["lines_not_asked"]["rule"], 1, "{frontier}");

    store
        .record(
            &operation,
            json!([issued("lease-1", LEASE, Some(landlord()))]),
        )
        .await;
    let frontier = store.frontier(&operation).await;
    let listed = tenure_items(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    assert_eq!(member_items(&listed[0]), [json!(DEED_LINE)], "{frontier}");
    assert!(listed[0].get("unattested").is_none(), "{frontier}");
}

/// A13.2: with both members on unbound required slots the group owes nothing yet: no item, no
/// entry holding the submission back, and one count in `lines_waiting`.
#[tokio::test]
async fn a_group_whose_every_member_waits_is_counted_once_and_holds_nothing_back() {
    let store = Store::lease(false).await;
    let operation = store.filled_lease(&["owner", "landlord"]).await;
    let frontier = store.frontier(&operation).await;
    assert!(tenure_items(&frontier).is_empty(), "{frontier}");
    assert!(
        of_step(&frontier, "act_blocked", SUBMIT_LEASE)
            .iter()
            .all(|blocked| blocked.get("documents_unmet").is_none()),
        "{frontier}"
    );
    assert_eq!(frontier["lines_waiting"]["slot_unbound"], 1, "{frontier}");
    let unmapped = frontier["issuer_unmapped"]
        .as_array()
        .expect("issuer_unmapped");
    assert!(
        unmapped.iter().any(|entry| entry["document_type"] == DEED
            && entry["issuer_class"] == "land-registry"
            && entry["subject"] == "owner"),
        "{frontier}"
    );
}

/// A36 reports asked optional and unstated lines, but not a rule-disabled line.
#[tokio::test]
async fn unmapped_includes_asked_non_owed_lines_and_excludes_rule_disabled_lines() {
    let store = Store::empty();
    let mut deed = held_form("TD-1", "6", DEED, "Title deed", Some("land-registry"));
    deed["terms"] =
        json!({"kinds":["party"], "roles":["holder", "applicant", "owner", "landlord"]});
    let mut application = lease_application(true);
    // The existing condition controls the deed instead of the mapped lease line.
    application["items"][2]["section"] = json!("Tenancy");
    application["items"][3]
        .as_object_mut()
        .unwrap()
        .remove("section");
    for document in [
        deed,
        held_form("LE-1", "7", LEASE, "Lease agreement", Some("landlord")),
        held_form("PH-1", "8", PHOTO, "Site photograph", Some("photographer")),
        held_form("SP-1", "9", SITE_PLAN, "Site plan", Some("planner")),
        application,
        lease_annex(),
    ] {
        store
            .call(author(), "forms.load", json!({"document":document}))
            .await;
    }
    store
        .define(json!({"operation_types":[lease_type()]}))
        .await;
    let operation = store.filled_lease(&[]).await;
    let frontier = store.frontier(&operation).await;
    let entries = frontier["issuer_unmapped"]
        .as_array()
        .expect("issuer_unmapped");
    for (document_type, class) in [(PHOTO, "photographer"), (SITE_PLAN, "planner")] {
        assert!(
            entries
                .iter()
                .any(|entry| entry["document_type"] == document_type
                    && entry["issuer_class"] == class),
            "{frontier}"
        );
    }
    assert!(
        !entries.iter().any(|entry| entry["document_type"] == DEED),
        "{frontier}"
    );
    assert_eq!(frontier["lines_not_asked"]["rule"], 1, "{frontier}");
}

/// A13.2: a member on an unbound slot is counted on its own beside the item of the member that
/// does not wait, and the item takes its type, line and supplier from that member, even when the
/// waiting one is printed first.
#[tokio::test]
async fn a_waiting_member_is_counted_beside_the_item_of_the_other() {
    let store = Store::lease(false).await;
    let deed_only = store.filled_lease(&["landlord"]).await;
    let frontier = store.frontier(&deed_only).await;
    let listed = tenure_items(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    assert_eq!(member_items(&listed[0]), [json!(DEED_LINE)], "{frontier}");
    assert_eq!(frontier["lines_waiting"]["slot_unbound"], 1, "{frontier}");

    let lease_only = store.filled_lease(&["owner"]).await;
    let frontier = store.frontier(&lease_only).await;
    let listed = tenure_items(&frontier);
    assert_eq!(listed.len(), 1, "{frontier}");
    let item = &listed[0];
    assert_eq!(member_items(item), [json!(LEASE_LINE)], "{item}");
    assert_eq!(item["document_type"], LEASE, "{item}");
    assert_eq!(item["line"]["item"], LEASE_LINE, "{item}");
    assert_eq!(item["supplier"], landlord_supplier(), "{item}");
    assert_eq!(frontier["lines_waiting"]["slot_unbound"], 1, "{frontier}");
}

const SECOND_LINE: &str = "Zoning certificate for the access road";

/// The application with two required lines for the certificate, and `more` after them.
fn two_certificate_lines(more: Value) -> Value {
    let mut lines = vec![
        requiring_line(LINE, 2, CERTIFICATE, json!({"necessity": "required"})),
        requiring_line(
            SECOND_LINE,
            3,
            CERTIFICATE,
            json!({"necessity": "required"}),
        ),
    ];
    lines.extend(more.as_array().expect("lines").iter().cloned());
    application_requiring(json!(lines))
}

/// The `document_missing` items of `document_type`.
fn missing_of(frontier: &Value, document_type: &str) -> Vec<Value> {
    missing(frontier)
        .into_iter()
        .filter(|item| item["document_type"] == document_type)
        .collect()
}

/// ADR-222 A14.1: every line missing the certificate names the owed issue step, and the
/// step's own owed item is taken out once.
#[tokio::test]
async fn every_missing_line_of_a_type_names_its_issue_step() {
    let store = Store::with_application(two_certificate_lines(json!([]))).await;
    let operation = store.permit().await;
    store.record(&operation, json!([act("fill-1", FILL)])).await;
    let frontier = store.frontier(&operation).await;

    let certificates = missing_of(&frontier, CERTIFICATE);
    assert_eq!(certificates.len(), 2, "{frontier}");
    let mut labels: Vec<&Value> = certificates
        .iter()
        .map(|item| &item["line"]["item"])
        .collect();
    labels.sort_by_key(|label| label.to_string());
    assert_eq!(labels, [&json!(SECOND_LINE), &json!(LINE)], "{frontier}");
    for item in &certificates {
        assert_eq!(
            item["issued_by_step"],
            json!({"step": ISSUE_CERTIFICATE, "identity": city()}),
            "{item}"
        );
    }
    assert!(
        of_step(&frontier, "act_owed", ISSUE_CERTIFICATE).is_empty(),
        "{frontier}"
    );
}

/// ADR-222 A14.1: a line of another type, supplied by another issuer, names no issue step,
/// while both certificate lines still do.
#[tokio::test]
async fn a_line_of_another_type_names_no_issue_step() {
    let store = Store::with_application(two_certificate_lines(json!([requiring_line(
        SURVEY_LINE,
        4,
        SURVEY,
        json!({"necessity": "required"})
    )])))
    .await;
    let operation = store.permit().await;
    store.record(&operation, json!([act("fill-1", FILL)])).await;
    let frontier = store.frontier(&operation).await;

    let surveys = missing_of(&frontier, SURVEY);
    assert_eq!(surveys.len(), 1, "{frontier}");
    assert_eq!(
        surveys[0]["supplier"],
        json!({"issuer_class": "surveyor"}),
        "{frontier}"
    );
    assert!(surveys[0].get("issued_by_step").is_none(), "{frontier}");
    let certificates = missing_of(&frontier, CERTIFICATE);
    assert_eq!(certificates.len(), 2, "{frontier}");
    for item in &certificates {
        assert_eq!(item["issued_by_step"]["step"], ISSUE_CERTIFICATE, "{item}");
    }
    assert!(
        of_step(&frontier, "act_owed", ISSUE_CERTIFICATE).is_empty(),
        "{frontier}"
    );
}

/// ADR-222 A14.1: an issue step owed by a slot other than the one holding the issuer class is
/// owed by another supplier, so no line names it and its owed item stays listed.
#[tokio::test]
async fn an_issue_step_owed_by_another_slot_is_named_by_no_line() {
    let store = Store::with_application(two_certificate_lines(json!([]))).await;
    let mut self_issued = permit_type();
    self_issued["id"] = json!("permit-self-issued");
    self_issued["steps"][1]["by"] = json!("applicant");
    store
        .define(json!({"operation_types": [self_issued]}))
        .await;
    let operation = store.open("permit-self-issued", bound()).await;
    store.record(&operation, json!([act("fill-1", FILL)])).await;
    let frontier = store.frontier(&operation).await;

    let certificates = missing_of(&frontier, CERTIFICATE);
    assert_eq!(certificates.len(), 2, "{frontier}");
    for item in &certificates {
        assert!(item.get("issued_by_step").is_none(), "{item}");
    }
    assert_eq!(
        of_step(&frontier, "act_owed", ISSUE_CERTIFICATE).len(),
        1,
        "{frontier}"
    );
}

/// ADR-222 A14.1: a certificate the municipality issued meets both lines, and the issue step
/// stays owed until its act.
#[tokio::test]
async fn a_certificate_meets_both_lines_and_the_issue_step_stays_owed() {
    let store = Store::with_application(two_certificate_lines(json!([]))).await;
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

    store
        .record(&operation, json!([act("certificate-1", ISSUE_CERTIFICATE)]))
        .await;
    let frontier = store.frontier(&operation).await;
    assert!(
        of_step(&frontier, "act_owed", ISSUE_CERTIFICATE).is_empty(),
        "{frontier}"
    );
}

/// A lease application, on `form` at revision 2030-01 when one is given.
fn lease_application_on(key: &str, form: Option<&str>) -> Value {
    let mut record = issued(key, LEASE_APPLICATION, None);
    if let Some(form) = form {
        record["form"] = json!(form);
        record["revision"] = json!("2030-01");
    }
    record
}

/// The forms of the revisions a frontier read.
fn forms_read(frontier: &Value) -> Vec<Value> {
    frontier["form_revisions"]
        .as_array()
        .unwrap_or_else(|| panic!("form_revisions: {frontier}"))
        .iter()
        .map(|row| row["form"].clone())
        .collect()
}

/// A15.3: a document that names its form has its type read through that form alone. The lease
/// application's first form holds the tenure group and the optional photograph, its annex the
/// site plan; a lease application recorded on one form leaves the other form's lines unread,
/// and one more application on no form reads both again.
#[tokio::test]
async fn a_document_on_one_form_reads_its_type_through_that_form_alone() {
    let store = Store::lease(false).await;

    let first = store.filled_lease(&[]).await;
    store
        .record(&first, json!([lease_application_on("la-1", Some("LA-1"))]))
        .await;
    let frontier = store.frontier(&first).await;
    assert_eq!(tenure_items(&frontier).len(), 1, "{frontier}");
    assert_eq!(
        frontier["lines_not_owed"],
        json!({"optional": 1, "no_necessity": 0}),
        "{frontier}"
    );
    assert!(
        !forms_read(&frontier).contains(&json!("LA-2")),
        "{frontier}"
    );

    let annex = store.filled_lease(&[]).await;
    store
        .record(&annex, json!([lease_application_on("la-2", Some("LA-2"))]))
        .await;
    let frontier = store.frontier(&annex).await;
    assert!(missing(&frontier).is_empty(), "{frontier}");
    assert_eq!(
        frontier["lines_not_owed"],
        json!({"optional": 0, "no_necessity": 1}),
        "{frontier}"
    );
    assert!(
        !forms_read(&frontier).contains(&json!("LA-1")),
        "{frontier}"
    );

    store
        .record(&annex, json!([lease_application_on("la-3", None)]))
        .await;
    let frontier = store.frontier(&annex).await;
    assert_eq!(tenure_items(&frontier).len(), 1, "{frontier}");
    assert_eq!(
        frontier["lines_not_owed"],
        json!({"optional": 1, "no_necessity": 1}),
        "{frontier}"
    );
}

/// A15.3: a document names a form its type contains, at a revision loaded for it, and a
/// revision only with its form. Nothing of a refused call is written.
#[tokio::test]
async fn a_document_names_a_form_its_type_contains() {
    let store = Store::lease(false).await;
    let operation = store.filled_lease(&[]).await;
    let before = store.frontier(&operation).await;
    for (form, revision, expected) in [
        (json!("TD-1"), Value::Null, "form_not_in_type"),
        (
            json!("TD-1"),
            Value::Null,
            "contains no form TD-1; it contains ",
        ),
        (
            json!("LA-1"),
            json!("2031-01"),
            "contains no revision 2031-01 of form LA-1",
        ),
        (Value::Null, json!("2030-01"), "given only with form"),
    ] {
        let mut item = lease_application_on("la-1", None);
        item["form"] = form;
        item["revision"] = revision;
        let params = json!({"operation": operation, "items": [item]});
        let refused = store
            .refused(office(), "operation.record", params.clone())
            .await;
        assert!(refused.contains(expected), "{params}: {refused}");
    }
    assert_eq!(
        store.frontier(&operation).await["records_applied"],
        before["records_applied"]
    );
}

/// A15.3: a document names any revision of its form the forms pack still holds, an earlier one
/// as well as the one loaded last; a revision never loaded is refused, naming every one held.
#[tokio::test]
async fn a_document_names_an_earlier_revision_of_its_form_still_loaded() {
    let store = Store::lease(false).await;
    let mut later = lease_application(false);
    later["revision"] = json!("2031-01");
    later["source"]["sha256"] = json!("c".repeat(64));
    let loaded = store
        .call(author(), "forms.load", json!({"document": later}))
        .await;
    assert_eq!(loaded["loaded"], true, "{loaded}");
    let operation = store.filled_lease(&[]).await;

    let earlier = lease_application_on("la-1", Some("LA-1"));
    assert_eq!(earlier["revision"], "2030-01");
    let mut current = lease_application_on("la-2", Some("LA-1"));
    current["revision"] = json!("2031-01");
    store.record(&operation, json!([earlier, current])).await;

    let mut never = lease_application_on("la-3", Some("LA-1"));
    never["revision"] = json!("2032-01");
    let refused = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [never]}),
        )
        .await;
    assert!(
        refused.contains("contains no revision 2032-01 of form LA-1")
            && refused.contains("LA-1 (2030-01)")
            && refused.contains("LA-1 (2031-01)"),
        "{refused}"
    );
}
