//! `operation.propose` (ADR-222 A15.6, Amendment 23) against an in-memory store holding the
//! joint filing of the acceptance cases and an office's own forms.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "filing-types";
const OFFICE: &str = "local";
const GOAL: &str = "zoning permit";
const D1: &str = "2030-01-01T00:00:00Z";
const D2: &str = "2030-01-02T00:00:00Z";
const D3: &str = "2030-01-03T00:00:00Z";

fn author() -> RequestIdentity {
    RequestIdentity {
        namespace: TYPES.to_owned(),
        actor_id: Some("type-author".to_owned()),
        visible_namespaces: vec![OFFICE.to_owned()],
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

fn reviewer() -> RequestIdentity {
    RequestIdentity {
        namespace: OFFICE.to_owned(),
        actor_id: Some("reviewer-y".to_owned()),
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
        let document: Value =
            serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
        store
            .call(
                author(),
                "operation.define",
                json!({"document": document, "namespace": TYPES}),
            )
            .await
            .expect("the joint filing is published");
        store.load(site_plan()).await;
        store.load(permit()).await;
        store
            .define(json!({"goal_list": {"version": 1, "goals": [{"term": GOAL}]}}))
            .await;
        store
            .define(json!({"word_list": {"version": 1, "words": [
                {"word": "granted", "means": "reached"}]}}))
            .await;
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

    async fn open(&self) -> String {
        let opened = self
            .clerk(
                "operation.open",
                json!({"goals": [GOAL], "observed_at": D1}),
            )
            .await
            .expect("opened");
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

    /// The groups of the goal, the larger first.
    async fn groups(&self) -> Vec<Value> {
        let traces = self
            .clerk("operation.traces", json!({"goal": GOAL}))
            .await
            .expect("traces");
        traces["groups"].as_array().expect("groups").clone()
    }

    async fn propose(&self, trace: &str) -> Result<Value, String> {
        self.clerk(
            "operation.propose",
            json!({"goal": GOAL, "trace": trace, "type": "permit-filing",
                "approvers": approvers()}),
        )
        .await
    }

    /// The proposals of the office as kg lists them, by id.
    async fn proposals(&self) -> Vec<(String, String)> {
        let listed = self
            .clerk(
                "list",
                json!({"kind": "proposal", "actor": "*", "limit": 500}),
            )
            .await
            .expect("kg list of proposals");
        listed["items"]
            .as_array()
            .unwrap_or_else(|| panic!("items in {listed}"))
            .iter()
            .map(|item| {
                (
                    item["id"].as_str().expect("id").to_owned(),
                    item["status"].as_str().expect("status").to_owned(),
                )
            })
            .collect()
    }
}

fn approvers() -> Value {
    json!({"slot:applicant": ["clerk"], "outcome": ["clerk"]})
}

/// The office's site plan, whose lines state the parcel number and the lot area.
fn site_plan() -> Value {
    json!({
        "form_id": "SP-1",
        "revision": "2030-01",
        "title": "Site plan",
        "source": {"url": "https://forms.example/SP-1.pdf", "sha256": "5".repeat(64)},
        "document_type": {"id": "site-plan", "name": "Site plan", "origin": "applicant"},
        "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
        "terms": {"kinds": ["person"], "roles": ["applicant", "preparer"]},
        "fields": [
            {"name": "parcel number", "definition": "The number of the parcel.", "value_type": "text"},
            {"name": "lot area", "definition": "The area of the lot.", "value_type": "text"}
        ],
        "items": [
            {"label": "Parcel", "page": 1, "order": 1, "item_kind": "text",
                "relation": "states", "about": "applicant", "field": "parcel number"},
            {"label": "Lot area", "page": 2, "order": 2, "item_kind": "text",
                "relation": "states", "about": "applicant", "field": "lot area"}
        ]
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

/// A filing of the permit: applicant `who` bound under the caller's slot name `slot`, then in
/// one change the submission of the permit with the parcel number it asks, a site plan and the
/// lot area the site plan states, then the permit granted.
async fn filing(store: &Store, slot: &str, who: &str) -> String {
    let operation = store.open().await;
    store
        .record(
            &operation,
            json!([
                {"kind": "binding", "key": "b1", "slot": slot, "identity": person(who),
                    "role": "applicant", "observed_at": D1},
                {"kind": "act", "key": "a1", "act_type": "submit", "by": slot,
                    "document_type": "permit", "observed_at": D2, "change": "c1"},
                {"kind": "fact", "key": "f1", "field": "parcel number", "value": "17",
                    "observed_at": D2, "change": "c1"},
                {"kind": "document", "key": "d1", "document_type": "site-plan",
                    "reference": "ref-d1", "digest": format!("sha256:{}", "3".repeat(64)),
                    "issued_by": person(who), "observed_at": D2, "change": "c1"},
                {"kind": "fact", "key": "f2", "field": "lot area", "value": "300",
                    "observed_at": D2, "change": "c1"},
                {"kind": "observation", "key": "o1", "word": "granted", "producer": "registry",
                    "observed_at": D3},
            ]),
        )
        .await;
    operation
}

/// A submission with no change: no parcel number before it, and no site plan.
async fn bare_filing(store: &Store, who: &str) -> String {
    let operation = store.open().await;
    store
        .record(
            &operation,
            json!([
                {"kind": "binding", "key": "b1", "slot": "applicant", "identity": person(who),
                    "role": "applicant", "observed_at": D1},
                {"kind": "act", "key": "a1", "act_type": "submit", "by": "applicant",
                    "document_type": "permit", "observed_at": D2},
                {"kind": "observation", "key": "o1", "word": "granted", "producer": "registry",
                    "observed_at": D3},
            ]),
        )
        .await;
    operation
}

/// The key of the group of `n` operations.
fn key_of(groups: &[Value], n: u64) -> String {
    groups
        .iter()
        .find(|group| group["n"] == json!(n))
        .and_then(|group| group["key"].as_str())
        .unwrap_or_else(|| panic!("a group of {n} in {groups:?}"))
        .to_owned()
}

#[tokio::test]
async fn a_group_gives_a_version_1_that_requires_what_its_forms_ask_and_measures_all_n() {
    let store = Store::new().await;
    let first = filing(&store, "applicant", "a1").await;
    // The caller's own slot name: its acts are read by the binding's role (A23.6).
    let second = filing(&store, "filer", "a2").await;
    let other = bare_filing(&store, "a3").await;
    let groups = store.groups().await;
    assert_eq!(groups.len(), 2, "{groups:?}");
    let key = key_of(&groups, 2);

    let proposed = store.propose(&key).await.expect("proposed");
    let candidate = &proposed["candidate"]["operation_types"][0];
    assert_eq!(candidate["id"], "permit-filing");
    assert_eq!(candidate["version"], 1);
    assert_eq!(
        candidate["slots"],
        json!([{"name": "applicant", "role": "applicant", "kind": "person",
            "repeats": false, "required": true}]),
        "{proposed}"
    );
    // The asked field is a requirement with its value type and no places; the field the site
    // plan of the same change states is a product read from it.
    assert_eq!(
        candidate["steps"],
        json!([{"name": "submit", "act": "submit", "by": "applicant", "document_type": "permit",
            "after": [], "outcome": true,
            "requires": [{"field": "parcel number", "value_type": "text"}],
            "produces": [{"field": "lot area", "class": "read"}]}]),
        "{proposed}"
    );
    assert_eq!(candidate["approvers"], approvers());
    assert_eq!(proposed["partial"], json!([]), "{proposed}");
    assert_eq!(proposed["order_not_observed"], json!([]), "{proposed}");

    // Every line carries the traces read that counted it; the requirement and the product carry
    // the form line that states them.
    let sources = proposed["sources"].as_array().expect("sources");
    assert!(sources
        .iter()
        .all(|source| source["observed"]["producer"] == "traces"
            && source["observed"]["n"] == 2
            && source["observed"]["of"] == 3
            && source["observed"]["trace"] == json!(key)));
    let line = |wanted: Value| {
        sources
            .iter()
            .find(|source| source["line"] == wanted)
            .unwrap_or_else(|| panic!("a source for {wanted} in {sources:?}"))
    };
    assert_eq!(
        line(json!({"step": "submit", "requires": "parcel number"}))["declared"],
        json!({"document_type": "permit", "form": "PR-1", "revision": "2030-01", "page": 1,
            "label": "Field", "source_digest": "6".repeat(64)})
    );
    assert_eq!(
        line(json!({"step": "submit", "produces": "lot area", "class": "read"}))["declared"],
        json!({"document_type": "site-plan", "form": "SP-1", "revision": "2030-01", "page": 2,
            "label": "Lot area", "source_digest": "5".repeat(64)})
    );
    assert!(line(json!({"slot": "applicant"})).get("declared").is_none());
    line(json!({"outcome": "submit"}));

    // The measure reads all N: the group's operations conform, the requirement met in the act's
    // own change counting as held; the bare filing departs on the parcel number.
    let measure = &proposed["measure"];
    assert_eq!(measure["of"], 3, "{measure}");
    assert_eq!(measure["departed"], 1, "{measure}");
    let departures = |operation: &str| {
        measure["operations"]
            .as_array()
            .expect("operations")
            .iter()
            .find(|row| row["operation"] == json!(operation))
            .unwrap_or_else(|| panic!("{operation} in {measure}"))["departures"]
            .clone()
    };
    assert_eq!(departures(&first), json!([]), "{measure}");
    assert_eq!(departures(&second), json!([]), "{measure}");
    let departed = departures(&other);
    assert!(departed.to_string().contains("parcel number"), "{departed}");

    // The kg proposal holds the note: the candidate, its digest and the sources.
    let id = proposed["proposal"].as_str().expect("proposal id");
    let held = store
        .clerk("get", json!({"id": id}))
        .await
        .expect("the kg proposal");
    let note = held.to_string();
    assert!(
        note.contains(proposed["candidate_digest"].as_str().expect("digest")),
        "{held}"
    );
    assert!(note.contains("\"sources\""), "{held}");
    assert_eq!(
        store.proposals().await,
        vec![(id.to_owned(), "open".to_owned())]
    );
}

#[tokio::test]
async fn each_refusal_writes_nothing() {
    let store = Store::new().await;
    filing(&store, "applicant", "a1").await;
    let key = key_of(&store.groups().await, 1);

    let published = store
        .call(
            author(),
            "operation.propose",
            json!({"goal": GOAL, "trace": key, "type": "joint-filing", "approvers": approvers(),
                "namespace": TYPES}),
        )
        .await
        .expect_err("a published type");
    assert!(published.contains("type_published"), "{published}");

    let unknown = store
        .propose(&"0".repeat(64))
        .await
        .expect_err("a key no group carries");
    assert!(unknown.contains("trace_unknown"), "{unknown}");

    let missing = store
        .clerk(
            "operation.propose",
            json!({"goal": GOAL, "trace": key, "type": "permit-filing"}),
        )
        .await
        .expect_err("no approvers");
    assert!(missing.contains("approver_part_missing"), "{missing}");
    assert!(missing.contains("outcome, slot:applicant"), "{missing}");

    assert_eq!(store.proposals().await, vec![]);
    // Control: the same call with approvers is accepted.
    store.propose(&key).await.expect("proposed");
    assert_eq!(store.proposals().await.len(), 1);
}

#[tokio::test]
async fn a_proposal_made_again_is_refused_while_open_and_after_a_rejection_of_the_same_set() {
    let store = Store::new().await;
    filing(&store, "applicant", "a1").await;
    let key = key_of(&store.groups().await, 1);

    let first = store.propose(&key).await.expect("proposed");
    let first_id = first["proposal"].as_str().expect("id").to_owned();
    let again = store.propose(&key).await.expect_err("open");
    assert!(again.contains("proposal_repeated"), "{again}");
    assert!(again.contains(&first_id), "{again}");

    // A withdrawal records no judgment: the proposal is made again at once.
    store
        .clerk("withdraw", json!({"id": first_id}))
        .await
        .expect("withdrawn");
    let second = store
        .propose(&key)
        .await
        .expect("proposed after a withdrawal");
    let second_id = second["proposal"].as_str().expect("id").to_owned();

    // A rejection refuses the same change over the same set counted.
    store
        .call(
            reviewer(),
            "review",
            json!({"id": second_id, "decision": "reject"}),
        )
        .await
        .expect("rejected");
    let rejected = store
        .propose(&key)
        .await
        .expect_err("rejected over the same set");
    assert!(rejected.contains("proposal_repeated"), "{rejected}");
    assert!(rejected.contains(&second_id), "{rejected}");

    // Control: once the set counted changes, it is made again.
    bare_filing(&store, "a3").await;
    store
        .propose(&key)
        .await
        .expect("proposed over a changed set");
}
