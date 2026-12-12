//! `operation.propose` (ADR-222 A15.6, Amendment 23) against an in-memory store holding the
//! joint filing of the acceptance cases and an office's own forms.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, Namespace, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry,
    VerbRegistryBuilder,
};
use khive_storage::types::PageRequest;
use khive_storage::{EventFilter, SqlStatement, SqlValue};
use khive_types::{EventKind, Pack};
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
    runtime: KhiveRuntime,
}

/// What a refused call must leave as it was: the proposals kg lists, the rows of
/// `operation_proposals`, kg's ProposalCreated events and the published definitions.
#[derive(Debug, PartialEq)]
struct Written {
    proposals: Vec<(String, String)>,
    rows: i64,
    created: usize,
    definitions: i64,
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
        let store = Self { registry, runtime };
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

    async fn execute(&self, sql: &str, params: Vec<SqlValue>) -> u64 {
        self.runtime
            .sql()
            .writer()
            .await
            .expect("sql writer")
            .execute(SqlStatement::new(sql, params))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    async fn count(&self, table: &str) -> i64 {
        let sql = format!("SELECT COUNT(*) AS count FROM {table}");
        let rows = self
            .runtime
            .sql()
            .reader()
            .await
            .expect("sql reader")
            .query_all(SqlStatement::new(&sql, vec![]))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
        rows[0].i64("count").expect("count")
    }

    async fn written(&self) -> Written {
        let token = self
            .runtime
            .authorize(Namespace::local())
            .expect("the office's token");
        let created = self
            .runtime
            .events(&token)
            .expect("event store")
            .query_events(
                EventFilter {
                    kinds: vec![EventKind::ProposalCreated],
                    ..Default::default()
                },
                PageRequest {
                    offset: 0,
                    limit: 1000,
                },
            )
            .await
            .expect("ProposalCreated events")
            .items
            .len();
        Written {
            proposals: self.proposals().await,
            rows: self.count("operation_proposals").await,
            created,
            definitions: self.count("operation_definitions").await,
        }
    }

    /// Dates the proposal `id` in kg's projection old enough for a cleanup of one day.
    async fn age(&self, id: &str) {
        assert_eq!(
            self.execute(
                "UPDATE proposals_open SET updated_at=?1 WHERE proposal_id=?2",
                vec![SqlValue::Integer(1_000_000), SqlValue::Text(id.to_owned())],
            )
            .await,
            1
        );
    }

    async fn cleanup(&self) {
        self.clerk("kg.proposal_cleanup", json!({"older_than": "1d"}))
            .await
            .expect("kg cleanup");
    }
}

/// The digest of a value's canonical form, every object's keys sorted, written here apart from
/// the pack's own.
fn digest(value: &Value) -> String {
    fn canonical(value: &Value) -> String {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<&String> = map.keys().collect();
                keys.sort();
                let members: Vec<String> = keys
                    .into_iter()
                    .map(|key| {
                        format!(
                            "{}:{}",
                            serde_json::to_string(key).expect("key"),
                            canonical(&map[key])
                        )
                    })
                    .collect();
                format!("{{{}}}", members.join(","))
            }
            Value::Array(items) => {
                let items: Vec<String> = items.iter().map(canonical).collect();
                format!("[{}]", items.join(","))
            }
            other => serde_json::to_string(other).expect("scalar"),
        }
    }
    format!(
        "blake3:{}",
        blake3::hash(canonical(value).as_bytes()).to_hex()
    )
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
    // identity narrows the read to the operations that bind it: the bare filing alone, in the
    // group it has in the whole read; an identity nobody binds reads no operation.
    for (who, expected) in [("a3", vec![key_of(&groups, 1)]), ("a9", vec![])] {
        let traces = store
            .clerk(
                "operation.traces",
                json!({"goal": GOAL, "identity": person(who)}),
            )
            .await
            .expect("traces");
        let keys: Vec<String> = traces["groups"]
            .as_array()
            .expect("groups")
            .iter()
            .map(|group| group["key"].as_str().expect("key").to_owned())
            .collect();
        assert_eq!(keys, expected, "{who}: {traces}");
    }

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
    // The word the group's operations ended on is declared, so the type takes it.
    assert_eq!(candidate["status_words"], json!(["granted"]), "{proposed}");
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

    // The kg proposal's change set, read back, holds the candidate, its digest and the sources,
    // and the digest is that of the candidate's canonical form.
    let id = proposed["proposal"].as_str().expect("proposal id");
    let held = store
        .clerk("get", json!({"id": id}))
        .await
        .expect("the kg proposal");
    let body = &held["changeset"]["note"]["properties"]["operation_proposal"];
    assert_eq!(body["candidate"], proposed["candidate"], "{held}");
    assert_eq!(body["sources"], proposed["sources"], "{held}");
    assert_eq!(
        body["candidate_digest"], proposed["candidate_digest"],
        "{held}"
    );
    assert_eq!(body["candidate_digest"], json!(digest(&body["candidate"])));
    assert_eq!(
        store.proposals().await,
        vec![(id.to_owned(), "open".to_owned())]
    );
}

/// An operation whose act is never followed by an observation whose word means reached.
async fn unreached(store: &Store) -> String {
    let operation = store.open().await;
    store
        .record(
            &operation,
            json!([
                {"kind": "binding", "key": "b1", "slot": "applicant", "identity": person("a9"),
                    "role": "applicant", "observed_at": D1},
                {"kind": "act", "key": "a1", "act_type": "lodge", "by": "applicant",
                    "document_type": "permit", "observed_at": D2},
            ]),
        )
        .await;
    operation
}

/// An operation whose act type holds `/`, which no name `define` accepts may hold.
async fn slashed(store: &Store) -> String {
    let operation = store.open().await;
    store
        .record(
            &operation,
            json!([
                {"kind": "binding", "key": "b1", "slot": "applicant", "identity": person("a8"),
                    "role": "applicant", "observed_at": D1},
                {"kind": "act", "key": "a1", "act_type": "sub/mit", "by": "applicant",
                    "document_type": "permit", "observed_at": D2},
                {"kind": "observation", "key": "o1", "word": "granted", "producer": "registry",
                    "observed_at": D3},
            ]),
        )
        .await;
    operation
}

/// The key of the one group that appeared since `before` was read.
async fn new_key(store: &Store, before: &[Value]) -> String {
    let held: Vec<&str> = before
        .iter()
        .filter_map(|group| group["key"].as_str())
        .collect();
    let groups = store.groups().await;
    let new: Vec<&str> = groups
        .iter()
        .filter_map(|group| group["key"].as_str())
        .filter(|key| !held.contains(key))
        .collect();
    assert_eq!(new.len(), 1, "{groups:?}");
    new[0].to_owned()
}

#[tokio::test]
async fn each_refusal_writes_nothing() {
    let store = Store::new().await;
    filing(&store, "applicant", "a1").await;
    let key = key_of(&store.groups().await, 1);
    let groups = store.groups().await;
    unreached(&store).await;
    let unreached_key = new_key(&store, &groups).await;
    let groups = store.groups().await;
    slashed(&store).await;
    let slashed_key = new_key(&store, &groups).await;
    let before = store.written().await;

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

    let mut extra = approvers();
    extra["slot:ghost"] = json!(["clerk"]);
    let unknown_part = store
        .clerk(
            "operation.propose",
            json!({"goal": GOAL, "trace": key, "type": "permit-filing", "approvers": extra}),
        )
        .await
        .expect_err("a part the candidate does not have");
    assert!(
        unknown_part.contains("approver_part_unknown"),
        "{unknown_part}"
    );

    let no_outcome = store
        .propose(&unreached_key)
        .await
        .expect_err("no observation means reached");
    assert!(no_outcome.contains("no_outcome"), "{no_outcome}");

    let invalid = store
        .propose(&slashed_key)
        .await
        .expect_err("a step name holding /");
    assert!(invalid.contains("invalid_name"), "{invalid}");

    assert_eq!(store.written().await, before);
    assert!(before.proposals.is_empty() && before.rows == 0 && before.created == 0);

    // Control: the same call with approvers is accepted, and writes the proposal and its row.
    store.propose(&key).await.expect("proposed");
    let after = store.written().await;
    assert_eq!(
        (after.proposals.len(), after.rows, after.created),
        (1, 1, 1),
        "{after:?}"
    );

    let repeated = store.propose(&key).await.expect_err("made again");
    assert!(repeated.contains("proposal_repeated"), "{repeated}");
    assert_eq!(store.written().await, after);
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

#[tokio::test]
async fn a_kg_proposal_whose_row_is_not_written_is_withdrawn_and_the_call_made_again() {
    let store = Store::new().await;
    filing(&store, "applicant", "a1").await;
    let key = key_of(&store.groups().await, 1);
    store
        .execute(
            "CREATE TRIGGER refuse_proposal_row BEFORE INSERT ON operation_proposals \
             BEGIN SELECT RAISE(ABORT, 'proposal row refused'); END",
            vec![],
        )
        .await;

    let failed = store.propose(&key).await.expect_err("the row write fails");
    assert!(failed.contains("proposal row refused"), "{failed}");
    let listed = store.proposals().await;
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].1, "withdrawn", "{listed:?}");
    assert_eq!(store.count("operation_proposals").await, 0);

    store
        .execute("DROP TRIGGER refuse_proposal_row", vec![])
        .await;
    let made = store.propose(&key).await.expect("made again");
    let id = made["proposal"].as_str().expect("id").to_owned();
    assert_ne!(id, listed[0].0);
    assert!(
        store.proposals().await.contains(&(id, "open".to_owned())),
        "{:?}",
        store.proposals().await
    );
    assert_eq!(store.count("operation_proposals").await, 1);
}

#[tokio::test]
async fn a_decision_kg_no_longer_lists_is_read_from_its_event_log() {
    // A rejection kg's cleanup archives still refuses the same set counted.
    let store = Store::new().await;
    filing(&store, "applicant", "a1").await;
    let key = key_of(&store.groups().await, 1);
    let first = store.propose(&key).await.expect("proposed");
    let first_id = first["proposal"].as_str().expect("id").to_owned();
    store
        .call(
            reviewer(),
            "review",
            json!({"id": first_id, "decision": "reject"}),
        )
        .await
        .expect("rejected");
    store.age(&first_id).await;
    store.cleanup().await;
    assert!(
        !store
            .proposals()
            .await
            .iter()
            .any(|(id, _)| *id == first_id),
        "cleanup archives the rejection: {:?}",
        store.proposals().await
    );
    let refused = store
        .propose(&key)
        .await
        .expect_err("rejected over the same set");
    assert!(refused.contains("proposal_repeated"), "{refused}");
    assert!(refused.contains(&first_id), "{refused}");
    assert!(refused.contains("(rejected)"), "{refused}");

    // A withdrawal is kept through cleanup: kg's cleanup leaves it listed, and it is made again.
    let store = Store::new().await;
    filing(&store, "applicant", "a1").await;
    let key = key_of(&store.groups().await, 1);
    let first = store.propose(&key).await.expect("proposed");
    let first_id = first["proposal"].as_str().expect("id").to_owned();
    store
        .clerk("withdraw", json!({"id": first_id}))
        .await
        .expect("withdrawn");
    store.age(&first_id).await;
    store.cleanup().await;
    assert!(store
        .proposals()
        .await
        .contains(&(first_id.clone(), "withdrawn".to_owned())));
    let second = store
        .propose(&key)
        .await
        .expect("proposed after a withdrawal and a cleanup");
    let second_id = second["proposal"].as_str().expect("id").to_owned();

    // A withdrawal kg lists nowhere is read as a withdrawal from its event log, not as a
    // rejection: it is made again.
    store
        .clerk("withdraw", json!({"id": second_id}))
        .await
        .expect("withdrawn");
    for id in [&first_id, &second_id] {
        assert_eq!(
            store
                .execute(
                    "DELETE FROM proposals_open WHERE proposal_id=?1",
                    vec![SqlValue::Text(id.to_string())],
                )
                .await,
            1
        );
    }
    assert!(store.proposals().await.is_empty());
    store
        .propose(&key)
        .await
        .expect("proposed after a withdrawal kg no longer lists");
}

#[tokio::test]
async fn a_second_version_1_proposal_is_accepted_while_the_first_is_open() {
    let store = Store::new().await;
    filing(&store, "applicant", "a1").await;
    bare_filing(&store, "a3").await;
    let groups = store.groups().await;
    assert_eq!(groups.len(), 2, "{groups:?}");
    let mut ids = Vec::new();
    for group in &groups {
        let key = group["key"].as_str().expect("key");
        let proposed = store.propose(key).await.expect("proposed");
        ids.push(proposed["proposal"].as_str().expect("id").to_owned());
    }
    assert_ne!(ids[0], ids[1]);
    let listed = store.proposals().await;
    for id in ids {
        assert!(listed.contains(&(id, "open".to_owned())), "{listed:?}");
    }
}

#[tokio::test]
async fn names_with_colon_at_and_hash_publish_through_define_and_its_graph_write() {
    // prepare states the parcel number on the site plan and submit asks it on the permit; the
    // candidate's names are rewritten to hold `:`, `@` and `#` and published through define.
    let store = Store::new().await;
    let operation = store.open().await;
    for items in [
        json!([{"kind": "binding", "key": "b1", "slot": "applicant", "identity": person("a1"),
            "role": "applicant", "observed_at": D1}]),
        json!([
            {"kind": "act", "key": "a0", "act_type": "prepare", "by": "applicant",
                "document_type": "site-plan", "observed_at": D1, "change": "c0"},
            {"kind": "fact", "key": "f0", "field": "parcel number", "value": "17",
                "observed_at": D1, "change": "c0"},
        ]),
        json!([
            {"kind": "act", "key": "a1", "act_type": "submit", "by": "applicant",
                "document_type": "permit", "observed_at": D2, "change": "c1"},
            {"kind": "fact", "key": "f1", "field": "parcel number", "value": "17",
                "observed_at": D2, "change": "c1"},
        ]),
        json!([{"kind": "observation", "key": "o1", "word": "granted", "producer": "registry",
            "observed_at": D3}]),
    ] {
        store.record(&operation, items).await;
    }
    let key = key_of(&store.groups().await, 1);
    let proposed = store.propose(&key).await.expect("proposed");

    let mut document = proposed["candidate"].clone();
    let held = &mut document["operation_types"][0];
    held["id"] = json!("named-filing");
    held["slots"][0]["name"] = json!("applicant:co");
    let renamed = |name: &str| format!("{name}@doc#1");
    for step in held["steps"].as_array_mut().expect("steps") {
        step["by"] = json!("applicant:co");
        let name = renamed(step["name"].as_str().expect("name"));
        step["name"] = json!(name);
        let after: Vec<String> = step["after"]
            .as_array()
            .expect("after")
            .iter()
            .map(|earlier| renamed(earlier.as_str().expect("a step name")))
            .collect();
        step["after"] = json!(after);
    }
    held["approvers"] = json!({"slot:applicant:co": ["clerk"], "outcome": ["clerk"]});
    store.define(document).await;

    let listed = store
        .clerk("list", json!({"kind": "concept", "limit": 200}))
        .await
        .expect("the working graph")
        .to_string();
    for name in ["applicant:co", "prepare@doc#1", "submit@doc#1"] {
        assert!(listed.contains(name), "{name} in {listed}");
    }
}
