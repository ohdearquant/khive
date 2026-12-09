//! Fields declared for roles: a line binding such a field loads when the
//! subject it is about holds one of the roles and is refused, naming the line,
//! the field and the role, when it holds another. A field declared for no role
//! binds a line about any subject. Run against an in-memory store with the kg
//! and forms packs installed.

use khive_pack_forms::FormsPack;
use khive_runtime::{KhiveRuntime, PackRegistry, RuntimeConfig, VerbRegistry, VerbRegistryBuilder};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_kg as _;

const REASON: &str = "request reason";
const NOTE: &str = "note";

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

    async fn refused(&self, verb: &str, params: Value) -> String {
        match self.registry.dispatch(verb, params.clone()).await {
            Ok(reply) => panic!("{verb} {params} was accepted: {reply}"),
            Err(error) => error.to_string(),
        }
    }

    async fn load(&self, document: Value) -> Value {
        let reply = self.call("forms.load", json!({"document": document})).await;
        assert_eq!(reply["loaded"], true, "{reply}");
        reply
    }

    async fn load_refused(&self, document: Value) -> String {
        self.refused("forms.load", json!({"document": document}))
            .await
    }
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

fn reason(roles: Option<Value>) -> Value {
    let mut field = json!({
        "name": REASON,
        "definition": "Why the request is made.",
        "value_type": "text",
    });
    if let Some(roles) = roles {
        field["roles"] = roles;
    }
    field
}

fn note() -> Value {
    json!({"name": NOTE, "definition": "Free text added by whoever fills the line.", "value_type": "text"})
}

/// A form with a requester and a reviewer, listing `fields` and printing `items`.
fn form(form_id: &str, n: u8, fields: Vec<Value>, items: Vec<Value>) -> Value {
    json!({
        "form_id": form_id,
        "revision": "2026-01",
        "title": format!("Request {form_id}"),
        "source": {"url": format!("https://forms.example/roles-{n}.pdf"), "sha256": n.to_string().repeat(64)},
        "terms": {"kinds": ["party"], "roles": ["requester", "reviewer"]},
        "subjects": [
            {"id": "requester", "kind": "party", "role": "requester"},
            {"id": "reviewer", "kind": "party", "role": "reviewer"}
        ],
        "fields": fields,
        "items": items,
    })
}

fn assert_role_refused(message: &str, label: &str, role: &str) {
    for part in [
        "field_role_refused",
        &format!("item \"{label}\""),
        &format!("whose role is \"{role}\""),
        &format!("field \"{REASON}\" is declared for \"requester\""),
    ] {
        assert!(message.contains(part), "{part:?} missing from: {message}");
    }
}

/// A field declared for the requester role loads on a line about a requester
/// and is refused, naming the field, the line and the role, on a line about a
/// reviewer: in the document that declares it, and in a later one.
#[tokio::test(flavor = "multi_thread")]
async fn a_field_declared_for_a_role_binds_only_lines_about_that_role() {
    let store = Store::new();
    let roles = Some(json!(["Requester"]));

    let message = store
        .load_refused(form(
            "ROLE-A",
            1,
            vec![reason(roles.clone())],
            vec![
                line("Reason for the request", 1, "requester", REASON),
                line("Reviewer's reason", 2, "reviewer", REASON),
            ],
        ))
        .await;
    assert_role_refused(&message, "Reviewer's reason", "reviewer");

    let loaded = store
        .load(form(
            "ROLE-A",
            1,
            vec![reason(roles.clone())],
            vec![line("Reason for the request", 1, "requester", REASON)],
        ))
        .await;
    assert_eq!(loaded["counts"]["fields"], 1, "{loaded}");

    // The field is held with the role's canonical name.
    let field = store
        .call("forms.neighbourhood", json!({"node": REASON}))
        .await;
    assert_eq!(field["field"]["roles"], json!(["requester"]), "{field}");

    // A later document that only names the field, and one that lists it again
    // without roles, keep the role.
    let by_name = store
        .load_refused(form(
            "ROLE-B",
            2,
            vec![],
            vec![line("Reviewer's reason", 1, "reviewer", REASON)],
        ))
        .await;
    assert_role_refused(&by_name, "Reviewer's reason", "reviewer");
    let relisted = store
        .load_refused(form(
            "ROLE-B",
            2,
            vec![reason(None)],
            vec![line("Reviewer's reason", 1, "reviewer", REASON)],
        ))
        .await;
    assert_role_refused(&relisted, "Reviewer's reason", "reviewer");

    store
        .load(form(
            "ROLE-B",
            2,
            vec![reason(None)],
            vec![line("Requester's reason", 1, "requester", REASON)],
        ))
        .await;
}

/// A field with no declared roles loads on any subject, as before.
#[tokio::test(flavor = "multi_thread")]
async fn a_field_with_no_roles_binds_a_line_about_any_subject() {
    let store = Store::new();
    store
        .load(form(
            "ROLE-C",
            3,
            vec![note(), reason(Some(json!(["requester", "reviewer"])))],
            vec![
                line("Requester's note", 1, "requester", NOTE),
                line("Reviewer's note", 2, "reviewer", NOTE),
                line("Requester's reason", 3, "requester", REASON),
                line("Reviewer's reason", 4, "reviewer", REASON),
            ],
        ))
        .await;
    let field = store
        .call("forms.neighbourhood", json!({"node": NOTE}))
        .await;
    assert_eq!(field["field"]["roles"], Value::Null, "{field}");
}

/// forms.add_item with same_as and forms.same refuse a line about a subject
/// whose role the field is not declared for, and bind one about a subject
/// whose role it is.
#[tokio::test(flavor = "multi_thread")]
async fn add_item_and_same_refuse_a_line_about_another_role() {
    let store = Store::new();
    store
        .load(form(
            "ROLE-D",
            4,
            vec![reason(Some(json!(["requester"])))],
            vec![line("Reason for the request", 1, "requester", REASON)],
        ))
        .await;

    let item = |label: &str, order: u32, about: &str| json!({"label": label, "page": 2, "order": order, "item_kind": "text", "filled_by": about, "about": about});
    let message = store
        .refused(
            "forms.add_item",
            json!({"form": "ROLE-D", "item": item("Reviewer's reason", 2, "reviewer"), "same_as": REASON}),
        )
        .await;
    assert_role_refused(&message, "Reviewer's reason", "reviewer");
    let added = store
        .call(
            "forms.add_item",
            json!({"form": "ROLE-D", "item": item("Second reason", 3, "requester"), "same_as": REASON}),
        )
        .await;
    assert_eq!(added["status"], "same", "{added}");

    // An item added without a field, then bound with forms.same.
    let unbound = store
        .call(
            "forms.add_item",
            json!({"form": "ROLE-D", "item": item("Reviewer's account", 4, "reviewer"), "field": reason(None)}),
        )
        .await;
    assert_eq!(unbound["status"], "match", "{unbound}");
    let id = unbound["item"]["id"].as_str().expect("item id").to_owned();
    let message = store
        .refused("forms.same", json!({"item": id, "field": REASON}))
        .await;
    assert_role_refused(&message, "Reviewer's account", "reviewer");

    let unbound = store
        .call(
            "forms.add_item",
            json!({"form": "ROLE-D", "item": item("Requester's account", 5, "requester"), "field": reason(None)}),
        )
        .await;
    let id = unbound["item"]["id"].as_str().expect("item id").to_owned();
    let bound = store
        .call("forms.same", json!({"item": id, "field": REASON}))
        .await;
    assert_eq!(bound["status"], "bound", "{bound}");
}

#[tokio::test(flavor = "multi_thread")]
async fn added_option_obeys_the_fields_subject_roles() {
    let store = Store::new();
    let field = json!({
        "name": "request decision", "definition": "The requester's decision.",
        "value_type": "choice", "roles": ["requester"],
        "values": [{"name": "yes", "definition": "The requester agrees."}]
    });
    let mut choice = line("Request decision", 1, "requester", "request decision");
    choice["item_kind"] = json!("choice");
    store
        .load(form("ROLE-OPTION", 7, vec![field], vec![choice]))
        .await;

    let before = store.call("forms.export", json!({})).await;
    let message = store
        .refused(
            "forms.add_item",
            json!({
                "form": "ROLE-OPTION",
                "item": {"label": "Reviewer's decision", "page": 1, "order": 2, "item_kind": "choice", "filled_by": "reviewer", "about": "reviewer"},
                "value": {"field": "request decision", "value": "yes"}
            }),
        )
        .await;
    assert!(message.contains("field_role_refused"), "{message}");
    assert_eq!(store.call("forms.export", json!({})).await, before);

    store
        .call(
            "forms.add_item",
            json!({
                "form": "ROLE-OPTION",
                "item": {"label": "Requester's agreement", "page": 1, "order": 3, "item_kind": "choice", "filled_by": "requester", "about": "requester"},
                "value": {"field": "request decision", "value": "yes"}
            }),
        )
        .await;
    let view = store
        .call("forms.neighbourhood", json!({"node": "ROLE-OPTION"}))
        .await;
    assert!(
        view["outline"]
            .as_array()
            .expect("outline")
            .iter()
            .any(|entry| { entry["label"] == "Requester's agreement" && entry["value"] == "yes" }),
        "{view}"
    );
}

/// A line about no subject holds no role, so it cannot bind a field declared
/// for roles: on a form that declares no subjects, `forms.load`,
/// `forms.add_item` with `same_as` and `forms.same` refuse it, while the same
/// form binds a field declared for no role.
#[tokio::test(flavor = "multi_thread")]
async fn a_line_about_no_subject_cannot_bind_a_field_declared_for_roles() {
    let store = Store::new();
    store
        .load(form(
            "ROLE-G",
            7,
            vec![reason(Some(json!(["requester"]))), note()],
            vec![line("Reason for the request", 1, "requester", REASON)],
        ))
        .await;

    let unattached = |label: &str, order: u32, field: Option<&str>| {
        let mut item = json!({
            "label": label,
            "page": 1,
            "order": order,
            "item_kind": "text",
            "filled_by": "customer",
        });
        if let Some(field) = field {
            item["field"] = json!(field);
        }
        item
    };
    let subjectless = |items: Vec<Value>| {
        let mut document = form("ROLE-H", 8, vec![], items);
        let fields = document.as_object_mut().expect("form document");
        fields.remove("subjects");
        fields.remove("terms");
        document
    };
    let refused_about_no_subject = |message: &str, label: &str| {
        for part in [
            "field_role_refused",
            &format!("item \"{label}\" is about no subject"),
            &format!("field \"{REASON}\" is declared for \"requester\""),
        ] {
            assert!(message.contains(part), "{part:?} missing from: {message}");
        }
    };

    let message = store
        .load_refused(subjectless(vec![unattached("Reason", 1, Some(REASON))]))
        .await;
    refused_about_no_subject(&message, "Reason");

    store
        .load(subjectless(vec![unattached("Note", 1, Some(NOTE))]))
        .await;
    let message = store
        .refused(
            "forms.add_item",
            json!({
                "form": "ROLE-H",
                "item": unattached("Added reason", 2, None),
                "same_as": REASON,
            }),
        )
        .await;
    refused_about_no_subject(&message, "Added reason");

    let unbound = store
        .call(
            "forms.add_item",
            json!({
                "form": "ROLE-H",
                "item": unattached("Unbound reason", 3, None),
                "field": reason(None),
            }),
        )
        .await;
    assert_eq!(unbound["status"], "match", "{unbound}");
    let id = unbound["item"]["id"].as_str().expect("item id").to_owned();
    let message = store
        .refused("forms.same", json!({"item": id, "field": REASON}))
        .await;
    refused_about_no_subject(&message, "Unbound reason");
    let bound = store
        .call("forms.same", json!({"item": id, "field": NOTE}))
        .await;
    assert_eq!(bound["status"], "bound", "{bound}");
}

/// A subject role written as an alias of a loaded role is held under the
/// role's canonical name, so a field declared for that role, by either
/// wording, binds a line about the subject.
#[tokio::test(flavor = "multi_thread")]
async fn a_subject_role_given_by_an_alias_holds_the_canonical_role() {
    let store = Store::new();
    let mut document = form(
        "ROLE-I",
        9,
        vec![reason(Some(json!(["Applicant"])))],
        vec![line("Reason for the request", 1, "requester", REASON)],
    );
    document["terms"]["roles"] = json!([
        {"name": "requester", "aliases": ["applicant"]},
        "reviewer"
    ]);
    document["subjects"][0]["role"] = json!("applicant");
    store.load(document).await;

    let subjects = store
        .call("forms.subjects", json!({"form": "ROLE-I"}))
        .await;
    assert!(
        subjects.to_string().contains("\"role\":\"requester\""),
        "{subjects}"
    );
    let field = store
        .call("forms.neighbourhood", json!({"node": REASON}))
        .await;
    assert_eq!(field["field"]["roles"], json!(["requester"]), "{field}");

    let mut later = form(
        "ROLE-J",
        10,
        vec![],
        vec![line("Applicant's reason", 1, "requester", REASON)],
    );
    later["subjects"][0]["role"] = json!("Applicant");
    store.load(later).await;
}

/// forms.split leaves the split field declared for its roles: the item it
/// moves goes to a new field declared for no role, as every field
/// forms.add_item, forms.same and forms.split create is, and a line about
/// another role is still refused on the field it was split from.
#[tokio::test(flavor = "multi_thread")]
async fn split_keeps_the_roles_on_the_field_it_splits() {
    let store = Store::new();
    store
        .load(form(
            "ROLE-K",
            11,
            vec![reason(Some(json!(["requester"])))],
            vec![line("Reason for the request", 1, "requester", REASON)],
        ))
        .await;

    let unbound = store
        .call(
            "forms.add_item",
            json!({
                "form": "ROLE-K",
                "item": {
                    "label": "Reviewer's account",
                    "page": 2,
                    "order": 2,
                    "item_kind": "text",
                    "filled_by": "reviewer",
                    "about": "reviewer",
                },
                "field": reason(None),
            }),
        )
        .await;
    assert_eq!(unbound["status"], "match", "{unbound}");
    let id = unbound["item"]["id"].as_str().expect("item id").to_owned();
    store
        .call(
            "forms.split",
            json!({
                "field": REASON,
                "item": id,
                "existing_name": "requester reason",
                "new_name": "review reason",
                "new_definition": "Why the reviewer decided as they did.",
            }),
        )
        .await;

    let kept = store
        .call("forms.neighbourhood", json!({"node": "requester reason"}))
        .await;
    assert_eq!(kept["field"]["roles"], json!(["requester"]), "{kept}");
    let narrow = store
        .call("forms.neighbourhood", json!({"node": "review reason"}))
        .await;
    assert_eq!(narrow["field"]["roles"], Value::Null, "{narrow}");

    let message = store
        .refused(
            "forms.add_item",
            json!({
                "form": "ROLE-K",
                "item": {
                    "label": "Reviewer's reason",
                    "page": 2,
                    "order": 3,
                    "item_kind": "text",
                    "filled_by": "reviewer",
                    "about": "reviewer",
                },
                "same_as": "requester reason",
            }),
        )
        .await;
    for part in [
        "field_role_refused",
        "item \"Reviewer's reason\"",
        "whose role is \"reviewer\"",
        "is declared for \"requester\"",
    ] {
        assert!(message.contains(part), "{part:?} missing from: {message}");
    }
}

/// Roles are declared by forms.load alone, with loaded roles, once each, and a
/// reused field keeps the roles it was loaded with.
#[tokio::test(flavor = "multi_thread")]
async fn roles_are_loaded_roles_and_a_reused_field_keeps_its_own() {
    let store = Store::new();
    let message = store
        .load_refused(form(
            "ROLE-E",
            5,
            vec![reason(Some(json!(["approver"])))],
            vec![line("Reason", 1, "requester", REASON)],
        ))
        .await;
    assert!(
        message.contains("declared for the role \"approver\", which is not a loaded role"),
        "{message}"
    );
    let message = store
        .load_refused(form(
            "ROLE-E",
            5,
            vec![reason(Some(json!(["requester", "REQUESTER"])))],
            vec![line("Reason", 1, "requester", REASON)],
        ))
        .await;
    assert!(
        message.contains("lists the role \"REQUESTER\" twice"),
        "{message}"
    );

    store
        .load(form(
            "ROLE-E",
            5,
            vec![reason(Some(json!(["requester"]))), note()],
            vec![
                line("Reason", 1, "requester", REASON),
                line("Note", 2, "reviewer", NOTE),
            ],
        ))
        .await;
    let message = store
        .load_refused(form(
            "ROLE-F",
            6,
            vec![reason(Some(json!(["reviewer"])))],
            vec![line("Reason", 1, "requester", REASON)],
        ))
        .await;
    assert!(
        message.contains(&format!(
            "field \"{REASON}\" is declared for \"requester\"; the document says \"reviewer\""
        )),
        "{message}"
    );
    let mut restricted = note();
    restricted["roles"] = json!(["requester"]);
    let message = store
        .load_refused(form(
            "ROLE-F",
            6,
            vec![restricted],
            vec![line("Note", 1, "requester", NOTE)],
        ))
        .await;
    assert!(
        message.contains(&format!(
            "field \"{NOTE}\" is declared for any role; the document says \"requester\""
        )),
        "{message}"
    );
    // The same roles in another order reuse the field.
    store
        .load(form(
            "ROLE-F",
            6,
            vec![reason(Some(json!(["Requester"])))],
            vec![line("Reason", 1, "requester", REASON)],
        ))
        .await;

    let item = json!({"label": "Extra reason", "page": 2, "order": 9, "item_kind": "text", "filled_by": "requester", "about": "requester"});
    let mut new_field = reason(Some(json!(["requester"])));
    new_field["name"] = json!("extra reason");
    let message = store
        .refused(
            "forms.add_item",
            json!({"form": "ROLE-F", "item": item, "field": new_field}),
        )
        .await;
    assert!(
        message.contains("gives roles, which forms.load takes"),
        "{message}"
    );
}
