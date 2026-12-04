//! operation.resolve and operation.decide (ADR-222 Amendment 1, A1.3): which slot of a type each
//! subject of a form fills, read from the forms pack's subjects and terms and from the decisions
//! kept beside the type, run against an in-memory store with kg, forms and operation installed.
//!
//! Form A is a municipality's permit application; form B is another municipality's, with other
//! subject names and the same roles.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const NS: &str = "permits";
const TYPE: &str = "permit-application";
const A: &str = "PERMIT-A";
const B: &str = "PERMIT-B";
const ID: &str = "identification number";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

fn caller() -> RequestIdentity {
    RequestIdentity {
        namespace: NS.to_owned(),
        actor_id: Some("permit-desk".to_owned()),
        ..Default::default()
    }
}

impl Store {
    fn new() -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some("permit-desk".to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("permit-desk".to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("kg, forms and operation are discovered through their factories");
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

    async fn dispatch(&self, verb: &str, mut params: Value) -> Result<Value, String> {
        params["namespace"] = json!(NS);
        self.registry
            .dispatch_with_identity(verb, params, Some(caller()))
            .await
            .map_err(|e| e.to_string())
    }

    async fn call(&self, verb: &str, params: Value) -> Value {
        self.dispatch(verb, params.clone())
            .await
            .unwrap_or_else(|e| panic!("{verb} {params}: {e}"))
    }

    async fn refused(&self, verb: &str, params: Value) -> String {
        match self.dispatch(verb, params.clone()).await {
            Ok(reply) => panic!("{verb} {params} was accepted: {reply}"),
            Err(error) => error,
        }
    }

    async fn load(&self, document: Value) {
        let reply = self
            .call("forms.load", json!({ "document": document }))
            .await;
        assert_eq!(reply["loaded"], true, "{reply}");
    }

    async fn define(&self, version: i64, co_applicant: bool) -> Value {
        self.call(
            "operation.define",
            json!({ "document": type_document(version, co_applicant) }),
        )
        .await
    }

    async fn resolve(&self, form: &str, extra: Value) -> Value {
        let mut params = json!({ "type": TYPE, "form": form });
        if let Value::Object(extra) = extra {
            params.as_object_mut().expect("object").extend(extra);
        }
        self.call("operation.resolve", params).await
    }

    async fn decide(&self, subjects: &[&str], slot: Option<&str>, reason: &str) -> Value {
        let mut params = json!({ "type": TYPE, "form": A, "subjects": subjects, "reason": reason });
        match slot {
            Some(slot) => params["slot"] = json!(slot),
            None => params["not_this_type"] = json!(true),
        }
        self.call("operation.decide", params).await["decision"].clone()
    }

    /// A store with form A loaded and the type published at version 1.
    async fn with_a() -> Self {
        let store = Self::new();
        store.load(form_a("2026-01", 1, true)).await;
        store.define(1, true).await;
        store
    }
}

fn type_document(version: i64, co_applicant: bool) -> Value {
    let mut slots = vec![json!({"name": "applicant", "kind": "person", "role": "applicant"})];
    if co_applicant {
        slots.push(json!({"name": "co_applicant", "kind": "Person", "role": "applicant", "qualifier": "additional"}));
    }
    slots.push(json!({"name": "parcel", "kind": "parcel", "role": "parcel"}));
    slots.push(
        json!({"name": "parcel_owner", "defined_by": {"relation": "owns", "slot": "parcel"}}),
    );
    json!({"operation_types": [{
        "id": TYPE,
        "version": version,
        "slots": slots,
        "steps": [
            {"name": "apply", "by": "applicant"},
            {"name": "consent", "by": "parcel_owner", "after": ["apply"], "outcome": true}
        ]
    }]})
}

fn form(
    form_id: &str,
    revision: &str,
    n: u8,
    terms: Value,
    subjects: Value,
    filler: &str,
) -> Value {
    let items: Vec<Value> = subjects
        .as_array()
        .expect("subjects")
        .iter()
        .enumerate()
        .map(|(i, subject)| {
            json!({
                "label": format!("{} number", subject["id"].as_str().expect("id")),
                "page": 1,
                "order": i + 1,
                "item_kind": "text",
                "filled_by": filler,
                "about": subject["id"],
                "field": ID,
            })
        })
        .collect();
    json!({
        "form_id": form_id,
        "revision": revision,
        "title": format!("Permit application {form_id}"),
        "source": {"url": format!("https://forms.example/permit-{n}.pdf"), "sha256": n.to_string().repeat(64)},
        "terms": terms,
        "subjects": subjects,
        "fields": [{"name": ID, "definition": "Number that identifies a party or a thing to the issuer.", "value_type": "identifier"}],
        "items": items,
    })
}

/// Form A: applicant, additional applicant, parcel, parcel owner (owns: parcel), the
/// applicant's mailing address (belongs to: applicant) and, unless dropped, the permit being
/// revoked.
fn form_a(revision: &str, n: u8, with_permit: bool) -> Value {
    let mut subjects = vec![
        json!({"id": "applicant", "kind": "person", "role": "applicant"}),
        json!({"id": "additional applicant", "kind": "person", "role": "applicant", "qualifier": "additional"}),
        json!({"id": "parcel", "kind": "parcel", "role": "parcel"}),
        json!({"id": "parcel owner", "kind": "person", "role": "owner", "relations": [{"relation": "owns", "to": "parcel"}]}),
        json!({"id": "mailing address", "kind": "address", "role": "mailing address", "relations": [{"relation": "belongs to", "to": "applicant"}]}),
    ];
    if with_permit {
        subjects.push(
            json!({"id": "permit being revoked", "kind": "permit", "role": "revoked permit"}),
        );
    }
    form(
        A,
        revision,
        n,
        json!({
            "kinds": ["person", "parcel", "address", "permit"],
            "roles": ["applicant", "parcel", "owner", "mailing address", "revoked permit"],
            "relations": ["owns", "belongs to"],
            "counting_qualifiers": ["first", "second", "additional"],
            "carrying_relations": ["belongs to"]
        }),
        Value::Array(subjects),
        "applicant",
    )
}

/// Form B: the same roles under other subject names, one of them named by an alias.
fn form_b() -> Value {
    form(
        B,
        "2026-01",
        5,
        json!({"roles": [{"name": "applicant", "aliases": ["petitioner"]}]}),
        json!([
            {"id": "petitioner", "kind": "person", "role": "petitioner"},
            {"id": "joint petitioner", "kind": "person", "role": "Petitioner", "qualifier": "Additional"},
            {"id": "lot", "kind": "parcel", "role": "parcel"},
            {"id": "lot owner", "kind": "person", "role": "owner", "relations": [{"relation": "owns", "to": "lot"}]},
            {"id": "petitioner address", "kind": "address", "role": "mailing address", "relations": [{"relation": "belongs to", "to": "petitioner"}]},
            {"id": "permit to revoke", "kind": "permit", "role": "revoked permit"}
        ]),
        "petitioner",
    )
}

fn entry<'a>(reply: &'a Value, subject: &str) -> &'a Value {
    reply["subjects"]
        .as_array()
        .expect("subjects")
        .iter()
        .find(|s| s["subject"] == subject)
        .unwrap_or_else(|| panic!("no entry for {subject}: {reply}"))
}

fn found(reply: &Value, subject: &str) -> (Value, Value) {
    let entry = entry(reply, subject);
    (entry["resolved_by"].clone(), entry["slot"].clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn a1_3_a_each_subject_of_form_a_resolves_by_its_rung_and_a_decision_settles_the_last() {
    let store = Store::with_a().await;
    let reply = store.resolve(A, json!({})).await;
    assert_eq!(reply["type"]["version"], 1, "{reply}");
    assert_eq!(reply["form"]["revision"], "2026-01", "{reply}");
    for (subject, by, slot) in [
        ("applicant", "role", json!("applicant")),
        ("additional applicant", "role", json!("co_applicant")),
        ("parcel", "role", json!("parcel")),
        ("parcel owner", "relation", json!("parcel_owner")),
        ("mailing address", "carried", json!("applicant")),
        ("permit being revoked", "no_slot", Value::Null),
    ] {
        assert_eq!(
            found(&reply, subject),
            (json!(by), slot),
            "{subject}: {reply}"
        );
    }
    assert_eq!(entry(&reply, "mailing address")["carried_by"], "applicant");
    assert_eq!(reply["lapsed"], json!([]));

    let decision = store
        .decide(
            &["Permit Being Revoked"],
            None,
            "The permit being revoked is the object of the application, not a party to it.",
        )
        .await;
    assert_eq!(decision["subjects"], json!(["permit being revoked"]));
    assert_eq!(decision["supersedes"], json!([]));
    let reply = store.resolve(A, json!({})).await;
    let permit = entry(&reply, "permit being revoked");
    assert_eq!(permit["resolved_by"], "decision", "{reply}");
    assert_eq!(permit["not_this_type"], true);
    assert_eq!(permit["decision"], decision["id"]);
    assert_eq!(reply["decisions_read"], 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a1_3_b_form_b_resolves_the_same_with_no_decision_written() {
    let store = Store::with_a().await;
    store
        .decide(&["permit being revoked"], None, "Not a party.")
        .await;
    store.load(form_b()).await;
    let reply = store.resolve(B, json!({})).await;
    for (subject, by, slot) in [
        ("petitioner", "role", json!("applicant")),
        ("joint petitioner", "role", json!("co_applicant")),
        ("lot", "role", json!("parcel")),
        ("lot owner", "relation", json!("parcel_owner")),
        ("petitioner address", "carried", json!("applicant")),
        ("permit to revoke", "no_slot", Value::Null),
    ] {
        assert_eq!(
            found(&reply, subject),
            (json!(by), slot),
            "{subject}: {reply}"
        );
    }
    assert_eq!(
        reply["decisions_read"], 0,
        "form A's decision is not form B's"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a1_3_c_a_decision_applies_while_its_subject_and_slot_exist_and_then_lapses() {
    let store = Store::with_a().await;
    let not_party = store
        .decide(&["permit being revoked"], None, "Not a party.")
        .await;
    let co = store
        .decide(
            &["additional applicant"],
            Some("co_applicant"),
            "The additional applicant signs as co-applicant.",
        )
        .await;

    // Type version 2 and form revision 2, the same slots and subjects: both still apply.
    store.define(2, true).await;
    store.load(form_a("2026-02", 2, true)).await;
    let reply = store.resolve(A, json!({})).await;
    assert_eq!(reply["type"]["version"], 2, "{reply}");
    assert_eq!(reply["form"]["revision"], "2026-02", "{reply}");
    assert_eq!(
        entry(&reply, "permit being revoked")["decision"],
        not_party["id"]
    );
    assert_eq!(
        found(&reply, "additional applicant"),
        (json!("decision"), json!("co_applicant"))
    );
    assert_eq!(entry(&reply, "additional applicant")["decision"], co["id"]);

    // A revision that drops the permit lists its decision as lapsed.
    store.load(form_a("2026-03", 3, false)).await;
    let reply = store.resolve(A, json!({})).await;
    assert_eq!(
        reply["lapsed"],
        json!([{"decision": not_party["id"], "subject": "permit being revoked"}]),
        "{reply}"
    );
    assert_eq!(reply["subjects"].as_array().expect("subjects").len(), 5);

    // A version that drops co_applicant: the subject is offered what the rungs would offer,
    // and its decision is named as lapsed; nothing binds it in the decision's place.
    store.define(3, false).await;
    let reply = store.resolve(A, json!({})).await;
    let extra = entry(&reply, "additional applicant");
    assert_eq!(extra["resolved_by"], "undecided", "{reply}");
    assert_eq!(extra["candidates"], json!(["applicant"]));
    assert_eq!(extra["lapsed"], co["id"]);
    assert_eq!(
        found(&reply, "applicant"),
        (json!("role"), json!("applicant"))
    );

    // Version 2, read by name, still has co_applicant, so the decision still applies there.
    let reply = store.resolve(A, json!({"version": 2})).await;
    assert_eq!(
        found(&reply, "additional applicant"),
        (json!("decision"), json!("co_applicant"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_later_decision_supersedes_the_earlier_one_for_each_subject_it_names() {
    let store = Store::with_a().await;
    let first = store
        .decide(
            &["permit being revoked", "parcel"],
            None,
            "Neither is a party.",
        )
        .await;
    let second = store
        .decide(
            &["parcel"],
            Some("parcel"),
            "The parcel is the parcel slot after all.",
        )
        .await;
    assert_eq!(second["supersedes"], json!([first["id"]]));
    let reply = store.resolve(A, json!({})).await;
    assert_eq!(entry(&reply, "parcel")["decision"], second["id"]);
    assert_eq!(
        found(&reply, "parcel"),
        (json!("decision"), json!("parcel"))
    );
    // The first still decides the subject the second does not name.
    assert_eq!(
        entry(&reply, "permit being revoked")["decision"],
        first["id"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn define_refuses_a_slot_term_the_namespace_does_not_hold() {
    let store = Store::new();
    let message = store
        .refused(
            "operation.define",
            json!({"document": type_document(1, true)}),
        )
        .await;
    assert!(message.contains("unknown_term"), "{message}");

    store.load(form_a("2026-01", 1, true)).await;
    let mut document = type_document(1, true);
    document["operation_types"][0]["slots"][0]["role"] = json!("stranger");
    let message = store
        .refused("operation.define", json!({"document": document}))
        .await;
    assert!(
        message.contains("unknown_term") && message.contains("stranger"),
        "{message}"
    );
    let mut document = type_document(1, true);
    document["operation_types"][0]["slots"][3]["defined_by"]["relation"] = json!("leases");
    let message = store
        .refused("operation.define", json!({"document": document}))
        .await;
    assert!(message.contains("leases"), "{message}");

    // A type whose slots name no term needs none.
    let mut document = type_document(1, true);
    document["operation_types"][0]["id"] = json!("plain");
    document["operation_types"][0]["slots"] =
        json!([{"name": "applicant"}, {"name": "parcel_owner"}]);
    let fresh = Store::new();
    fresh
        .call("operation.define", json!({"document": document}))
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn decide_refuses_what_the_form_or_the_type_does_not_have_and_writes_nothing() {
    let store = Store::with_a().await;
    let base = json!({"type": TYPE, "form": A, "reason": "A reason."});
    let with = |extra: Value| {
        let mut params = base.clone();
        params
            .as_object_mut()
            .expect("object")
            .extend(extra.as_object().expect("object").clone());
        params
    };
    for (extra, expected) in [
        (
            json!({"subjects": ["ghost"], "not_this_type": true}),
            "unknown_subject",
        ),
        (
            json!({"subjects": ["parcel"], "slot": "nowhere"}),
            "unknown_slot",
        ),
        (
            json!({"subjects": ["parcel"], "slot": "parcel", "not_this_type": true}),
            "exactly one",
        ),
        (json!({"subjects": ["parcel"]}), "exactly one"),
        (json!({"subjects": [], "not_this_type": true}), "subjects"),
        (
            json!({"subjects": ["parcel"], "not_this_type": true, "type": "elsewhere"}),
            "unknown_type",
        ),
    ] {
        let message = store.refused("operation.decide", with(extra.clone())).await;
        assert!(message.contains(expected), "{extra}: {message}");
    }
    let reply = store.resolve(A, json!({})).await;
    assert_eq!(reply["decisions_read"], 0, "{reply}");
}

/// A type in which `assign` produces `produced` and the outcome `issue` requires `required`
/// as `value_type`, with no `after` between them.
fn flow_document(id: &str, required: &str, value_type: &str, produced: &str) -> Value {
    json!({"operation_types": [{
        "id": id,
        "version": 1,
        "slots": [{"name": "clerk"}],
        "steps": [
            {"name": "assign", "by": "clerk", "produces": [{"field": produced, "class": "stated"}]},
            {"name": "issue", "by": "clerk", "requires": [{"field": required, "value_type": value_type}], "outcome": true}
        ]
    }]})
}

fn stamp(act: Option<&str>) -> Value {
    let mut step_type = json!({"id": "stamp", "version": 1, "by": "clerk",
        "requires": [{"field": ID, "value_type": "identifier"}]});
    if let Some(act) = act {
        step_type["act"] = json!(act);
    }
    step_type
}

#[tokio::test(flavor = "multi_thread")]
async fn define_names_only_loaded_fields_by_their_canonical_name_and_value_type() {
    let store = Store::new();
    let define = |document: Value| json!({ "document": document });
    let message = store
        .refused(
            "operation.define",
            define(flow_document("t", ID, "identifier", ID)),
        )
        .await;
    assert!(
        message.contains("unknown_field") && message.contains(ID),
        "{message}"
    );

    let mut form = form_a("2026-01", 1, true);
    form["fields"][0]["aliases"] = json!(["id number"]);
    store.load(form).await;
    let cases = [
        (
            flow_document("t", "id number", "identifier", ID),
            "unknown_field",
            "answers to",
        ),
        (
            flow_document("t", "applicant", "identifier", ID),
            "unknown_field",
            "not a field",
        ),
        (
            flow_document("t", ID, "identifier", "ghost field"),
            "unknown_field",
            "(forms.neighbourhood: no form, field or term is named \"ghost field\")",
        ),
        (
            flow_document("t", ID, "text", ID),
            "value_type_mismatch",
            "identifier",
        ),
        (
            json!({"step_types": [{"id": "stamp", "version": 1, "by": "clerk",
                "requires": [{"field": ID, "value_type": "text"}]}]}),
            "value_type_mismatch",
            "stamp",
        ),
    ];
    for (document, code, part) in cases {
        let message = store
            .refused("operation.define", define(document.clone()))
            .await;
        assert!(
            message.contains(code) && message.contains(part),
            "{document}: {message}"
        );
    }
    let reply = store
        .call(
            "operation.define",
            define(flow_document(
                "t",
                "Identification Number",
                "identifier",
                ID,
            )),
        )
        .await;
    assert_eq!(reply["published"][0]["id"], "t", "{reply}");
    // The canonical name is what is stored: the type written with it is the one published.
    let again = store
        .call(
            "operation.define",
            define(flow_document("t", ID, "identifier", ID)),
        )
        .await;
    assert_eq!(again["published"], json!([]), "{again}");
    assert_eq!(
        again["already_published"][0]["digest"], reply["published"][0]["digest"],
        "{again}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_step_type_published_alone_is_pinned_later_and_its_version_holds_one_definition() {
    let store = Store::new();
    store.load(form_a("2026-01", 1, true)).await;
    let given = json!({ "document": {"step_types": [stamp(None)]} });
    let first = store.call("operation.define", given.clone()).await;
    assert_eq!(first["step_types_published"][0]["id"], "stamp", "{first}");
    assert_eq!(first["published"], json!([]));
    let again = store.call("operation.define", given).await;
    assert_eq!(again["step_types_published"], json!([]), "{again}");
    assert_eq!(
        again["step_types_already_published"][0]["digest"],
        first["step_types_published"][0]["digest"]
    );

    let pinning = json!({ "document": {"operation_types": [{
        "id": "stamped",
        "version": 1,
        "slots": [{"name": "clerk"}],
        "steps": [{"name": "stamp", "step_type": {"id": "stamp", "version": 1}, "outcome": true}]
    }]} });
    let typed = store.call("operation.define", pinning).await;
    assert_eq!(typed["published"][0]["id"], "stamped", "{typed}");
    assert_eq!(typed["step_types_published"], json!([]));

    let message = store
        .refused(
            "operation.define",
            json!({ "document": {"step_types": [stamp(Some("seal"))]} }),
        )
        .await;
    assert!(message.contains("version_conflict"), "{message}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_source_order_names_loaded_document_types_and_its_version_holds_one_order() {
    let store = Store::new();
    let order = |version: i64, places: Value| json!({ "document": {"source_order": {"version": version, "places": places}} });
    store.load(form_a("2026-01", 1, true)).await;
    // Form B is not loaded yet, so it is no place.
    let message = store
        .refused("operation.define", order(1, json!([A, B])))
        .await;
    assert!(
        message.contains("unknown_place")
            && message.contains(&format!(
                "(forms.neighbourhood: no document type \"{B}\" is loaded)"
            )),
        "{message}"
    );
    for (places, what) in [
        (json!([format!("{A}@2026-01")]), "a form revision"),
        (json!([ID]), "a field"),
        (json!(["kind:person"]), "a term"),
        (json!(["PERMIT-C"]), "nothing loaded"),
    ] {
        let message = store.refused("operation.define", order(1, places)).await;
        assert!(message.contains("unknown_place"), "{what}: {message}");
    }

    store.load(form_b()).await;
    // Nothing refused above was written: version 1 is published fresh here.
    let first = store
        .call("operation.define", order(1, json!([B, A])))
        .await;
    assert_eq!(first["source_order_published"]["version"], 1, "{first}");
    assert_eq!(first["source_order_already_published"], Value::Null);
    assert_eq!(first["published"], json!([]));
    let again = store
        .call("operation.define", order(1, json!([B, A])))
        .await;
    assert_eq!(again["source_order_published"], Value::Null, "{again}");
    assert_eq!(
        again["source_order_already_published"]["digest"],
        first["source_order_published"]["digest"]
    );
    let message = store
        .refused("operation.define", order(1, json!([A, B])))
        .await;
    assert!(message.contains("version_conflict"), "{message}");

    // A second start applies the schema again over the table it already made.
    store
        .registry
        .apply_schema_plans_with_map(&Default::default(), store._runtime.backend())
        .expect("the schema applies again on a store that holds it");
    let next = store
        .call("operation.define", order(2, json!([A, B])))
        .await;
    assert_eq!(next["source_order_published"]["version"], 2, "{next}");
}

/// ADR-222 A15.3: on an operation opened with no type, the slots are the operation's bindings.
#[tokio::test(flavor = "multi_thread")]
async fn an_operation_opened_with_no_type_resolves_against_its_bindings() {
    // Form A is loaded and no type is published yet, so the namespace opens an operation with
    // no type.
    let held = Store::new();
    held.load(form_a("2026-01", 1, true)).await;
    let store = &held;
    let opened = |params: Value| async move {
        store.call("operation.open", params).await["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    };
    let operation = opened(json!({})).await;
    let person = |key: &str| json!({"kind": "person", "key": key});
    let record = |items: Value| {
        store.call(
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
    };
    record(json!([
        {"kind": "binding", "key": "b1", "slot": "applicant", "identity": person("p1"), "role": "applicant"},
        {"kind": "binding", "key": "b2", "slot": "applicant", "identity": person("p2"),
            "role": "applicant", "qualifier": "additional"},
        {"kind": "binding", "key": "b3", "slot": "lot", "identity": {"kind": "parcel", "key": "l1"}, "role": "parcel"},
        {"kind": "binding", "key": "b4", "slot": "owner", "identity": person("o1"), "role": "owner"},
    ]))
    .await;
    let resolve = || {
        store.call(
            "operation.resolve",
            json!({"operation": operation, "form": A}),
        )
    };

    let reply = resolve().await;
    assert_eq!(reply["operation"]["id"], json!(operation), "{reply}");
    assert_eq!(reply["operation"]["namespace"], NS, "{reply}");
    assert_eq!(reply["form"]["revision"], "2026-01", "{reply}");
    assert_eq!(reply["bindings_read"], 4, "{reply}");
    assert_eq!(reply["decisions_read"], 0, "{reply}");
    assert_eq!(reply["lapsed"], json!([]), "{reply}");
    assert!(reply.get("type").is_none(), "{reply}");
    for (subject, by, slot) in [
        ("applicant", "role", json!("applicant")),
        // The slot's second entry, with the qualifier; an untyped slot repeats, so two subjects
        // take it.
        ("additional applicant", "role", json!("applicant")),
        ("parcel", "role", json!("lot")),
        ("parcel owner", "role", json!("owner")),
        ("mailing address", "carried", json!("applicant")),
        ("permit being revoked", "no_slot", Value::Null),
    ] {
        assert_eq!(
            found(&reply, subject),
            (json!(by), slot),
            "{subject}: {reply}"
        );
    }
    assert_eq!(entry(&reply, "mailing address")["carried_by"], "applicant");

    // A slot of another name with the owner slot's kind, role and qualifier: the subject is
    // offered both, not the first bound.
    record(json!([
        {"kind": "binding", "key": "b5", "slot": "signer", "identity": person("s1"), "role": "owner"},
    ]))
    .await;
    let reply = resolve().await;
    assert_eq!(reply["bindings_read"], 5, "{reply}");
    let owner = entry(&reply, "parcel owner");
    assert_eq!(owner["resolved_by"], "undecided", "{reply}");
    assert_eq!(owner["candidates"], json!(["owner", "signer"]), "{reply}");
    assert_eq!(found(&reply, "parcel"), (json!("role"), json!("lot")));

    let both = store
        .refused(
            "operation.resolve",
            json!({"operation": operation, "type": TYPE, "form": A}),
        )
        .await;
    assert!(
        both.contains("operation and type are not given together"),
        "{both}"
    );
    let neither = store.refused("operation.resolve", json!({"form": A})).await;
    assert!(
        neither.contains("type is required, or operation"),
        "{neither}"
    );
    // Once the namespace publishes the type it opens no operation, with a type or without one.
    store.define(1, true).await;
    let refused = store.refused("operation.open", json!({})).await;
    assert!(refused.contains("instance_in_type_namespace"), "{refused}");
    // A type's operations are opened outside the namespace that publishes it.
    let office = RequestIdentity {
        namespace: "permit-office".to_owned(),
        actor_id: Some("permit-desk".to_owned()),
        visible_namespaces: vec![NS.to_owned()],
        ..Default::default()
    };
    let typed = store
        .registry
        .dispatch_with_identity(
            "operation.open",
            json!({"type": TYPE}),
            Some(office.clone()),
        )
        .await
        .expect("a typed open from the office")["operation_id"]
        .clone();
    let message = store
        .registry
        .dispatch_with_identity(
            "operation.resolve",
            json!({"operation": typed, "form": A}),
            Some(office),
        )
        .await
        .expect_err("an operation opened with a type")
        .to_string();
    assert!(
        message.contains("operation_typed") && message.contains(TYPE),
        "{message}"
    );
}
