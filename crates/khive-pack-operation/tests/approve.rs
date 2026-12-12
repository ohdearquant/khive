//! `operation.contract` and `operation.approve` (ADR-222 A15.7, A21.3, A23.1, A25) against an
//! in-memory store: approvals of a published type, and of a version 1 proposal whose last
//! approval publishes it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRequest, KhiveRuntime, PackRegistry,
    RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{SqlStatement, SqlValue};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "filing-types";
const OFFICE: &str = "office-2";
const GOAL: &str = "zoning permit";
const PROPOSER: &str = "type-author";
const APPROVER: &str = "approver-z";
const SECOND: &str = "approver-w";
const REVIEW_STOPPED: &str = "the settling review is stopped";

/// Refuses kg `review` while `stop_review` is set: the process stopped after the publishing unit
/// and before the review that settles the kg proposal.
#[derive(Debug, Default)]
struct StopReview {
    stop_review: AtomicBool,
}

impl Gate for StopReview {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if self.stop_review.load(Ordering::SeqCst) && request.verb.as_str() == "review" {
            return Ok(GateDecision::deny(REVIEW_STOPPED));
        }
        AllowAllGate.check(request)
    }
}

fn caller(actor: &str, namespace: &str, visible: &[&str]) -> RequestIdentity {
    RequestIdentity {
        namespace: namespace.to_owned(),
        actor_id: Some(actor.to_owned()),
        visible_namespaces: visible.iter().map(|ns| (*ns).to_owned()).collect(),
        owned_namespaces: vec![namespace.to_owned()],
        ..Default::default()
    }
}

fn proposer() -> RequestIdentity {
    caller(PROPOSER, TYPES, &[OFFICE])
}

fn approver() -> RequestIdentity {
    caller(APPROVER, TYPES, &[OFFICE])
}

fn second() -> RequestIdentity {
    caller(SECOND, TYPES, &[OFFICE])
}

fn office() -> RequestIdentity {
    caller("preparer-1", OFFICE, &[TYPES])
}

struct Store {
    registry: VerbRegistry,
    runtime: KhiveRuntime,
    gate: Arc<StopReview>,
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
            actor_id: Some(PROPOSER.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let gate = Arc::new(StopReview::default());
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(PROPOSER.to_owned()));
        builder.with_gate(gate.clone());
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self {
            registry,
            runtime,
            gate,
        }
    }

    async fn dispatch(
        &self,
        who: RequestIdentity,
        verb: &str,
        mut params: Value,
    ) -> Result<Value, String> {
        if let Value::Object(map) = &mut params {
            map.insert("namespace".to_owned(), json!(who.namespace));
        }
        self.registry
            .dispatch_with_identity(verb, params, Some(who))
            .await
            .map_err(|error| error.to_string())
    }

    async fn call(&self, who: RequestIdentity, verb: &str, params: Value) -> Value {
        let shown = params.to_string();
        self.dispatch(who, verb, params)
            .await
            .unwrap_or_else(|e| panic!("{verb} {shown}: {e}"))
    }

    async fn refused(&self, who: RequestIdentity, verb: &str, params: Value) -> String {
        let shown = params.to_string();
        match self.dispatch(who, verb, params).await {
            Ok(reply) => panic!("{verb} {shown} was accepted: {reply}"),
            Err(error) => error,
        }
    }

    async fn count(&self, sql: &str, params: Vec<SqlValue>) -> i64 {
        let mut reader = self.runtime.sql().reader().await.expect("sql reader");
        let row = reader
            .query_row(SqlStatement::new(sql, params))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
            .expect("a count row");
        row.i64("count").expect("count")
    }

    async fn approvals(&self) -> i64 {
        self.count("SELECT COUNT(*) AS count FROM operation_approvals", vec![])
            .await
    }

    async fn definitions(&self) -> i64 {
        self.count(
            "SELECT COUNT(*) AS count FROM operation_definitions WHERE namespace = ?1",
            vec![SqlValue::Text(TYPES.to_owned())],
        )
        .await
    }

    async fn list(&self, version: i64, approvers: Value) -> Result<Value, String> {
        self.dispatch(
            proposer(),
            "operation.define",
            json!({"document": {"approver_list": {"version": version, "approvers": approvers}}}),
        )
        .await
    }

    async fn status(&self, id: &str) -> String {
        let listed = self
            .call(
                approver(),
                "list",
                json!({"kind": "proposal", "actor": "*", "limit": 500}),
            )
            .await;
        listed["items"]
            .as_array()
            .unwrap_or_else(|| panic!("items in {listed}"))
            .iter()
            .find(|item| item["id"] == json!(id))
            .and_then(|item| item["status"].as_str())
            .unwrap_or_else(|| panic!("{id} in {listed}"))
            .to_owned()
    }

    /// The working graph of the types namespace, as kg lists its concepts.
    async fn graph(&self) -> String {
        self.call(approver(), "list", json!({"kind": "concept", "limit": 500}))
            .await
            .to_string()
    }

    /// The sources the kg proposal's change set holds (A23.2).
    async fn sources(&self, id: &str) -> Value {
        let held = self.call(approver(), "get", json!({"id": id})).await;
        held["changeset"]["note"]["properties"]["operation_proposal"]["sources"].clone()
    }

    /// Dates the proposal `id` in kg's projection old enough for a cleanup of one day, runs that
    /// cleanup, and checks kg no longer lists it.
    async fn archive(&self, id: &str) {
        let dated = self
            .runtime
            .sql()
            .writer()
            .await
            .expect("sql writer")
            .execute(SqlStatement::new(
                "UPDATE proposals_open SET updated_at=?1 WHERE proposal_id=?2",
                vec![SqlValue::Integer(1_000_000), SqlValue::Text(id.to_owned())],
            ))
            .await
            .expect("dated");
        assert_eq!(dated, 1);
        self.call(
            proposer(),
            "kg.proposal_cleanup",
            json!({"older_than": "1d"}),
        )
        .await;
        let listed = self
            .call(
                approver(),
                "list",
                json!({"kind": "proposal", "actor": "*", "limit": 500}),
            )
            .await;
        assert!(
            !listed["items"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["id"] == json!(id))),
            "cleanup archives {id}: {listed}"
        );
    }

    async fn contract(&self, id: &str) -> Value {
        self.call(approver(), "operation.contract", json!({"proposal": id}))
            .await
    }

    /// `who` approves `part` of the proposal's version 1 in `role`, at the digest `contract` gives.
    async fn approve(
        &self,
        who: RequestIdentity,
        id: &str,
        contract: &Value,
        part: &str,
        role: &str,
    ) -> Result<Value, String> {
        self.dispatch(
            who,
            "operation.approve",
            json!({"type": "permit-filing", "version": 1, "part": part,
                "part_digest": part_of(contract, part)["digest"], "role": role, "proposal": id}),
        )
        .await
    }
}

fn part_of<'a>(contract: &'a Value, name: &str) -> &'a Value {
    contract["parts"]
        .as_array()
        .unwrap_or_else(|| panic!("parts in {contract}"))
        .iter()
        .find(|part| part["part"] == json!(name))
        .unwrap_or_else(|| panic!("part {name} in {contract}"))
}

fn part_names(contract: &Value) -> Vec<String> {
    let mut names: Vec<String> = contract["parts"]
        .as_array()
        .unwrap_or_else(|| panic!("parts in {contract}"))
        .iter()
        .map(|part| part["part"].as_str().expect("part name").to_owned())
        .collect();
    names.sort();
    names
}

/// The office's forms, goal list and word list.
async fn office_setup(store: &Store) {
    store
        .call(
            office(),
            "forms.load",
            json!({"document": {
                "form_id": "PR-1",
                "revision": "2030-01",
                "title": "Permit",
                "source": {"url": "https://forms.example/PR-1.pdf", "sha256": "6".repeat(64)},
                "document_type": {"id": "permit", "name": "Permit", "origin": "applicant"},
                "subjects": [{"id": "applicant", "kind": "person", "role": "applicant"}],
                "terms": {"kinds": ["person"], "roles": ["applicant"]},
                "fields": [{"name": "parcel number", "definition": "The number of the parcel.",
                    "value_type": "text"}],
                "items": [{"label": "Field", "page": 1, "order": 1, "item_kind": "text",
                    "about": "applicant", "filled_by": "applicant", "field": "parcel number"}]
            }}),
        )
        .await;
    for document in [
        json!({"goal_list": {"version": 1, "goals": [{"term": GOAL}]}}),
        json!({"word_list": {"version": 1, "words": [{"word": "granted", "means": "reached"}]}}),
    ] {
        store
            .call(office(), "operation.define", json!({"document": document}))
            .await;
    }
}

/// An operation of the office opened with no type: an applicant bound, the acts given in order,
/// then the goal reached. Gives the key of the trace group it is in.
async fn office_operation(store: &Store, acts: &[&str]) -> String {
    let before: Vec<Value> = groups(store).await;
    let opened = store
        .call(office(), "operation.open", json!({"goals": [GOAL]}))
        .await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let mut items = vec![json!({"kind": "binding", "key": "b1", "slot": "applicant",
        "identity": {"kind": "person", "key": "a1"}, "role": "applicant",
        "observed_at": "2030-01-01T00:00:00Z"})];
    for (index, act) in acts.iter().enumerate() {
        items.push(
            json!({"kind": "act", "key": format!("a{index}"), "act_type": act,
            "by": "applicant", "observed_at": format!("2030-01-0{}T00:00:00Z", index + 2)}),
        );
    }
    items.push(
        json!({"kind": "observation", "key": "o1", "word": "granted",
        "producer": "registry", "observed_at": "2030-01-09T00:00:00Z"}),
    );
    store
        .call(
            office(),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await;
    groups(store)
        .await
        .into_iter()
        .filter_map(|group| group["key"].as_str().map(str::to_owned))
        .find(|key| !before.iter().any(|group| group["key"] == json!(key)))
        .expect("a new trace group")
}

async fn groups(store: &Store) -> Vec<Value> {
    let traces = store
        .call(office(), "operation.traces", json!({"goal": GOAL}))
        .await;
    traces["groups"].as_array().cloned().unwrap_or_default()
}

async fn propose(store: &Store, key: &str) -> String {
    let proposed = store
        .call(
            proposer(),
            "operation.propose",
            json!({"goal": GOAL, "trace": key, "type": "permit-filing",
                "approvers": {"slot:applicant": ["clerk"], "outcome": ["clerk"]}}),
        )
        .await;
    proposed["proposal"]
        .as_str()
        .unwrap_or_else(|| panic!("proposal id in {proposed}"))
        .to_owned()
}

/// A store with one office operation proposed as permit-filing v1, and an approver list giving
/// the approver and the second approver the clerk role.
async fn proposed_store() -> (Store, String) {
    let store = Store::new();
    office_setup(&store).await;
    let key = office_operation(&store, &["submit"]).await;
    let id = propose(&store, &key).await;
    store
        .list(
            1,
            json!([{"actor": APPROVER, "roles": ["clerk"]}, {"actor": SECOND, "roles": ["clerk"]}]),
        )
        .await
        .expect("approver list");
    (store, id)
}

/// Both parts approved, by two actors: the second approval publishes.
async fn approve_all(store: &Store, id: &str) -> Value {
    let contract = store.contract(id).await;
    let first = store
        .approve(approver(), id, &contract, "outcome", "clerk")
        .await
        .expect("outcome approved");
    assert_eq!(first["published"], Value::Null, "{first}");
    store
        .approve(second(), id, &contract, "slot:applicant", "clerk")
        .await
        .expect("slot approved")
}

// The candidate is read from the kg proposal's change set, where `propose` put it: if kg's
// `ProposalCreated` payload stops holding the change set under the path the pack reads, this
// contract is refused as proposal_unknown.
#[tokio::test]
async fn the_candidate_is_read_where_the_kg_payload_holds_it() {
    let store = Store::new();
    office_setup(&store).await;
    let key = office_operation(&store, &["submit"]).await;
    let proposed = store
        .call(
            proposer(),
            "operation.propose",
            json!({"goal": GOAL, "trace": key, "type": "permit-filing",
                "approvers": {"slot:applicant": ["clerk"], "outcome": ["clerk"]}}),
        )
        .await;
    let id = proposed["proposal"].as_str().expect("proposal id");
    let contract = store.contract(id).await;
    assert_eq!(
        contract["proposal"]["candidate_digest"], proposed["candidate_digest"],
        "{contract}"
    );
    assert_eq!(contract["id"], "permit-filing");
    assert_eq!(contract["version"], 1);
    assert_eq!(contract["author"], PROPOSER);
    assert_eq!(contract["proposal"]["status"], "open");
    assert_eq!(contract["proposal"]["closed"], false);
    assert_eq!(contract["approved"], false);
    assert_eq!(part_names(&contract), vec!["outcome", "slot:applicant"]);
    for part in contract["parts"].as_array().expect("parts") {
        assert_eq!(part["approvals"], json!([]), "{part}");
        assert_eq!(part["approvers"], json!(["clerk"]), "{part}");
        assert!(part["digest"]
            .as_str()
            .is_some_and(|digest| !digest.is_empty()));
    }
    // The kg proposal itself holds the note under the same member.
    let held = store.call(approver(), "get", json!({"id": id})).await;
    assert!(held.to_string().contains("operation_proposal"), "{held}");
    // Nothing of the type is published by proposing it.
    assert_eq!(store.definitions().await, 0);
}

// A23.1: a proposal of this pack is a kg proposal with its operation_proposals row. A kg proposal
// made by hand with the same note, digest beside its candidate, has no row and is refused
// proposal_unknown by contract and by approve, writing nothing. Control: the proposal propose made
// reads.
#[tokio::test]
async fn a_kg_proposal_made_by_hand_with_the_note_shape_is_unknown() {
    let (store, id) = proposed_store().await;
    let contract = store.contract(&id).await;
    let held = store.call(proposer(), "get", json!({"id": id})).await;
    let note = held["changeset"]["note"].clone();
    assert!(
        note["properties"]["operation_proposal"]["candidate_digest"].is_string(),
        "{held}"
    );
    let made = store
        .call(
            proposer(),
            "propose",
            json!({"title": "permit-filing version 1", "description": "made by hand",
                "changeset": {"kind": "add_note", "note": note}}),
        )
        .await;
    let forged = made["full_id"].as_str().expect("kg proposal id").to_owned();
    assert_eq!(store.status(&forged).await, "open");

    let read = store
        .refused(
            approver(),
            "operation.contract",
            json!({"proposal": forged}),
        )
        .await;
    assert!(read.contains("proposal_unknown"), "{read}");
    let approved = store
        .approve(approver(), &forged, &contract, "outcome", "clerk")
        .await
        .expect_err("no row names it");
    assert!(approved.contains("proposal_unknown"), "{approved}");
    assert_eq!(store.approvals().await, 0);
    assert_eq!(store.definitions().await, 0);

    // A kg proposal no row names is unknown whatever its note holds, a malformed one included.
    let mut broken = note.clone();
    broken["properties"]["operation_proposal"] = json!({"candidate": "not a document"});
    let made = store
        .call(
            proposer(),
            "propose",
            json!({"title": "permit-filing version 1", "description": "made by hand",
                "changeset": {"kind": "add_note", "note": broken}}),
        )
        .await;
    let malformed = made["full_id"].as_str().expect("kg proposal id").to_owned();
    let read = store
        .refused(
            approver(),
            "operation.contract",
            json!({"proposal": malformed}),
        )
        .await;
    assert!(read.contains("proposal_unknown"), "{read}");
    let approved = store
        .approve(approver(), &malformed, &contract, "outcome", "clerk")
        .await
        .expect_err("no row names it");
    assert!(approved.contains("proposal_unknown"), "{approved}");
    assert_eq!(store.approvals().await, 0);

    assert_eq!(store.contract(&id).await["proposal"]["id"], json!(id));
}

// A25.5: approvals through a proposal are written where the proposal is kept, so a contract of a
// proposal lists the approvals of that namespace, whichever namespace the call names. A caller
// naming the office reads the types namespace's approval of the proposal.
#[tokio::test]
async fn a_contract_through_a_proposal_lists_the_approvals_where_the_proposal_is_kept() {
    let (store, id) = proposed_store().await;
    let contract = store.contract(&id).await;
    store
        .approve(approver(), &id, &contract, "outcome", "clerk")
        .await
        .expect("outcome approved");
    let read = store
        .call(office(), "operation.contract", json!({"proposal": id}))
        .await;
    assert_eq!(read["namespace"], TYPES, "{read}");
    assert_eq!(read["approvals_namespace"], TYPES, "{read}");
    let approvals = &part_of(&read, "outcome")["approvals"];
    assert_eq!(approvals.as_array().map(Vec::len), Some(1), "{read}");
    assert_eq!(approvals[0]["actor"], APPROVER, "{read}");
    assert_eq!(part_of(&read, "slot:applicant")["approvals"], json!([]));
    // An approval through the proposal is written where it is kept, so the office's is refused.
    let elsewhere = store
        .approve(office(), &id, &contract, "slot:applicant", "clerk")
        .await
        .expect_err("the proposal is kept in the types namespace");
    assert!(
        elsewhere.contains("proposal_not_in_write_namespace"),
        "{elsewhere}"
    );
    assert_eq!(store.approvals().await, 1);

    // After the proposal publishes, its contract still lists the approvals of the namespace it is
    // kept in, whichever namespace the call names.
    store
        .approve(second(), &id, &contract, "slot:applicant", "clerk")
        .await
        .expect("slot approved");
    let read = store
        .call(office(), "operation.contract", json!({"proposal": id}))
        .await;
    assert_eq!(read["published_from_proposal"], true, "{read}");
    assert_eq!(read["approvals_namespace"], TYPES, "{read}");
    assert_eq!(read["approved"], true, "{read}");
    let outcome = &part_of(&read, "outcome")["approvals"];
    assert_eq!(outcome[0]["actor"], APPROVER, "{read}");
    let slot = &part_of(&read, "slot:applicant")["approvals"];
    assert_eq!(slot[0]["actor"], SECOND, "{read}");
}

#[tokio::test]
async fn the_approver_list_refusals_write_nothing() {
    let store = Store::new();
    office_setup(&store).await;
    let key = office_operation(&store, &["submit"]).await;
    let id = propose(&store, &key).await;
    let contract = store.contract(&id).await;

    // No list in the namespace, then a newest list that gives no actor a role.
    let none = store
        .approve(approver(), &id, &contract, "outcome", "clerk")
        .await
        .expect_err("no list");
    assert!(none.contains("no_approvers_listed"), "{none}");
    let published = store.list(1, json!([])).await.expect("an empty list");
    assert_eq!(
        published["approver_list_published"]["version"], 1,
        "{published}"
    );
    let empty = store
        .approve(approver(), &id, &contract, "outcome", "clerk")
        .await
        .expect_err("an empty list");
    assert!(empty.contains("no_approvers_listed"), "{empty}");

    // The same version again is already published; another list under it is refused.
    let again = store.list(1, json!([])).await.expect("the same list again");
    assert_eq!(
        again["approver_list_already_published"]["version"], 1,
        "{again}"
    );
    let conflict = store
        .list(1, json!([{"actor": APPROVER, "roles": ["clerk"]}]))
        .await
        .expect_err("another list under version 1");
    assert!(conflict.contains("version_conflict"), "{conflict}");
    let twice = store
        .list(
            2,
            json!([{"actor": APPROVER, "roles": ["clerk"]}, {"actor": APPROVER, "roles": ["auditor"]}]),
        )
        .await
        .expect_err("an actor named twice");
    assert!(twice.contains("invalid_document"), "{twice}");

    // The newest list is the one read: the approver holds auditor, the proposer clerk.
    store
        .list(
            2,
            json!([{"actor": APPROVER, "roles": ["auditor"]}, {"actor": PROPOSER, "roles": ["clerk"]}]),
        )
        .await
        .expect("list v2");
    let not_held = store
        .approve(approver(), &id, &contract, "outcome", "clerk")
        .await
        .expect_err("a role the list does not give");
    assert!(not_held.contains("role_not_held"), "{not_held}");
    let not_allowed = store
        .approve(approver(), &id, &contract, "outcome", "auditor")
        .await
        .expect_err("a role the part does not allow");
    assert!(not_allowed.contains("role_not_allowed"), "{not_allowed}");
    let author = store
        .approve(proposer(), &id, &contract, "outcome", "clerk")
        .await
        .expect_err("the proposer");
    assert!(author.contains("approver_is_author"), "{author}");

    // Refusals of the call and of the part.
    let no_role = store
        .refused(
            approver(),
            "operation.approve",
            json!({"type": "permit-filing", "version": 1, "part": "outcome",
                "part_digest": part_of(&contract, "outcome")["digest"], "proposal": id}),
        )
        .await;
    assert!(no_role.contains("role is required"), "{no_role}");
    let unknown = store
        .refused(
            approver(),
            "operation.approve",
            json!({"type": "permit-filing", "version": 1, "part": "slot:nobody",
                "part_digest": "0".repeat(64), "role": "auditor", "proposal": id}),
        )
        .await;
    assert!(unknown.contains("part_unknown"), "{unknown}");
    let mismatch = store
        .refused(
            approver(),
            "operation.approve",
            json!({"type": "permit-filing", "version": 1, "part": "outcome",
                "part_digest": "0".repeat(64), "role": "auditor", "proposal": id}),
        )
        .await;
    assert!(mismatch.contains("part_digest_mismatch"), "{mismatch}");
    let named = store
        .refused(
            approver(),
            "operation.approve",
            json!({"type": "other-type", "version": 1, "part": "outcome",
                "part_digest": part_of(&contract, "outcome")["digest"], "role": "auditor",
                "proposal": id}),
        )
        .await;
    assert!(named.contains("proposal_type_mismatch"), "{named}");
    assert_eq!(store.approvals().await, 0);

    // Control: the caller listed in an allowed role is accepted, and its row keeps that role.
    store
        .list(3, json!([{"actor": APPROVER, "roles": ["clerk"]}]))
        .await
        .expect("list v3");
    let approved = store
        .approve(approver(), &id, &contract, "outcome", "clerk")
        .await
        .expect("approved");
    assert_eq!(approved["written"], true, "{approved}");
    assert_eq!(approved["approved"], false, "{approved}");
    assert_eq!(store.approvals().await, 1);
    let read = store.contract(&id).await;
    assert_eq!(
        part_of(&read, "outcome")["approvals"][0]["role"],
        "clerk",
        "{read}"
    );
    // The same row again is written once.
    let replay = store
        .approve(approver(), &id, &contract, "outcome", "clerk")
        .await
        .expect("the same approval again");
    assert_eq!(replay["already_approved"], true, "{replay}");
    assert_eq!(store.approvals().await, 1);
}

#[tokio::test]
async fn the_last_approval_publishes_the_proposal_and_a_second_proposal_is_then_refused() {
    let store = Store::new();
    office_setup(&store).await;
    let first_key = office_operation(&store, &["submit"]).await;
    let second_key = office_operation(&store, &["submit", "check"]).await;
    let first = propose(&store, &first_key).await;
    // A second version 1 proposal for the type is accepted while the first is open.
    let other = propose(&store, &second_key).await;
    store
        .list(
            1,
            json!([{"actor": APPROVER, "roles": ["clerk"]}, {"actor": SECOND, "roles": ["clerk"]}]),
        )
        .await
        .expect("approver list");
    let other_contract = store.contract(&other).await;
    assert!(!store.graph().await.contains("permit-filing"));

    let published = approve_all(&store, &first).await;
    assert_eq!(published["approved"], true, "{published}");
    assert_eq!(published["published"]["id"], "permit-filing", "{published}");
    assert_eq!(published["published"]["version"], 1, "{published}");
    assert_eq!(published["review"], json!({"sent": true}), "{published}");
    assert!(
        published["graph"]
            .as_array()
            .is_some_and(|graph| !graph.is_empty()),
        "{published}"
    );
    assert_ne!(store.status(&first).await, "open");
    let definitions = store.definitions().await;
    assert!(definitions > 0);
    assert!(store.graph().await.contains("permit-filing"));

    // The published version records its author and the proposal, and every part counts.
    let read = store
        .call(
            approver(),
            "operation.contract",
            json!({"type": "permit-filing", "version": 1}),
        )
        .await;
    assert_eq!(read["author"], PROPOSER, "{read}");
    assert_eq!(read["proposal"]["id"], json!(first), "{read}");
    assert_eq!(read["approved"], true, "{read}");
    assert_eq!(read["digest"], published["published"]["digest"], "{read}");

    // The other proposal now refuses inside its unit and writes no row. This is also what the
    // second of two identical propose calls made at once gets, as both pass the repeat check
    // (A23.1): its approvals refuse type_published once the first publishes.
    let approvals = store.approvals().await;
    let refused = store
        .approve(approver(), &other, &other_contract, "outcome", "clerk")
        .await
        .expect_err("the type is published");
    assert!(refused.contains("type_published"), "{refused}");
    assert_eq!(store.approvals().await, approvals);
    assert_eq!(store.definitions().await, definitions);
}

// A version 1 proposed from traces declares the status words its operations recorded, so an
// operation of the published type takes the word the traced operations ended on. A word none of
// them recorded is still refused.
#[tokio::test]
async fn a_published_proposal_takes_the_status_words_its_operations_recorded() {
    let (store, id) = proposed_store().await;
    let held = store.call(proposer(), "get", json!({"id": id})).await;
    let candidate = &held["changeset"]["note"]["properties"]["operation_proposal"]["candidate"];
    assert_eq!(
        candidate["operation_types"][0]["status_words"],
        json!(["granted"]),
        "{held}"
    );
    let published = approve_all(&store, &id).await;
    assert_eq!(published["published"]["version"], 1, "{published}");

    let opened = store
        .call(
            office(),
            "operation.open",
            // The version is approved where it was published, not here, so this namespace
            // opens it unapproved.
            json!({"type": "permit-filing", "version": 1, "unapproved": true,
                "bindings": {"applicant": {"kind": "person", "key": "a1"}}}),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let word = |key: &str, word: &str| {
        json!({"operation": operation, "items": [{"kind": "observation", "key": key,
            "word": word, "producer": "registry", "observed_at": "2030-01-09T00:00:00Z"}]})
    };
    store
        .call(office(), "operation.record", word("o1", "granted"))
        .await;
    let refused = store
        .refused(office(), "operation.record", word("o2", "withdrawn"))
        .await;
    assert!(refused.contains("unknown_status_word"), "{refused}");
}

// A23.8 step 5: a crash between the publishing unit and the settling review leaves the version
// published and the kg proposal open; approve again settles it and writes no second version.
#[tokio::test]
async fn a_stop_before_the_settling_review_is_settled_by_approving_again() {
    let (store, id) = proposed_store().await;
    store.gate.stop_review.store(true, Ordering::SeqCst);
    let published = approve_all(&store, &id).await;
    assert_eq!(published["published"]["version"], 1, "{published}");
    assert_eq!(published["review"]["sent"], false, "{published}");
    assert!(
        published["review"]["error"]
            .as_str()
            .is_some_and(|error| error.contains(REVIEW_STOPPED)),
        "{published}"
    );
    assert_eq!(store.status(&id).await, "open");
    let definitions = store.definitions().await;
    let approvals = store.approvals().await;

    store.gate.stop_review.store(false, Ordering::SeqCst);
    let contract = store.contract(&id).await;
    assert_eq!(contract["published_from_proposal"], true, "{contract}");
    let settled = store
        .approve(approver(), &id, &contract, "outcome", "clerk")
        .await
        .expect("approve again");
    assert_eq!(settled["already_published"], true, "{settled}");
    assert_eq!(settled["written"], false, "{settled}");
    assert_eq!(settled["already_approved"], true, "{settled}");
    assert_eq!(settled["approved"], true, "{settled}");
    assert_eq!(settled["review"], json!({"sent": true}), "{settled}");
    // The graph is derived again: here it already holds the version, so nothing changes.
    let graph = settled["graph"]
        .as_array()
        .expect("the graph written again");
    assert!(!graph.is_empty(), "{settled}");
    assert!(
        graph.iter().all(|written| written["status"] == "unchanged"),
        "{settled}"
    );
    assert_ne!(store.status(&id).await, "open");
    assert_eq!(store.definitions().await, definitions);
    assert_eq!(store.approvals().await, approvals);
}

#[tokio::test]
async fn published_proposal_recovery_requires_a_valid_approver() {
    let (store, id) = proposed_store().await;
    store
        .list(
            2,
            json!([
                {"actor": APPROVER, "roles": ["clerk", "auditor"]},
                {"actor": SECOND, "roles": ["clerk"]},
                {"actor": PROPOSER, "roles": ["clerk"]}
            ]),
        )
        .await
        .expect("list v2");
    let contract = store.contract(&id).await;
    let cases = [
        (proposer(), "clerk", "approver_is_author"),
        (
            caller("unlisted", TYPES, &[OFFICE]),
            "clerk",
            "role_not_held",
        ),
        (approver(), "auditor", "role_not_allowed"),
    ];
    let mut refusals = Vec::new();
    for (who, role, code) in &cases {
        let refusal = store
            .approve(who.clone(), &id, &contract, "outcome", role)
            .await
            .expect_err("invalid approver before publication");
        assert!(refusal.contains(*code), "{refusal}");
        refusals.push(refusal);
    }

    store.gate.stop_review.store(true, Ordering::SeqCst);
    let published = approve_all(&store, &id).await;
    assert_eq!(published["review"]["sent"], false, "{published}");
    assert_eq!(store.status(&id).await, "open");
    store.gate.stop_review.store(false, Ordering::SeqCst);
    store
        .list(
            3,
            json!([
                {"actor": APPROVER, "roles": ["clerk", "auditor"]},
                {"actor": PROPOSER, "roles": ["clerk"]}
            ]),
        )
        .await
        .expect("list v3");

    // Leave a graph property in need of repair so a rewrite cannot go unnoticed.
    let changed = store
        .runtime
        .sql()
        .writer()
        .await
        .expect("sql writer")
        .execute(SqlStatement::new(
            "UPDATE entities SET properties=json_set(properties, '$.digest', 'missing'), \
             version=version+1 WHERE namespace=?1 AND entity_type='operation_type' AND name='permit-filing'",
            vec![SqlValue::Text(TYPES.to_owned())],
        ))
        .await
        .expect("graph property changed");
    assert_eq!(changed, 1);
    let graph = store.graph().await;
    assert!(graph.contains("missing"), "{graph}");
    let definitions = store.definitions().await;
    let approvals = store.approvals().await;

    for ((who, role, code), before) in cases.iter().zip(&refusals) {
        let after = store
            .approve(who.clone(), &id, &contract, "outcome", role)
            .await
            .expect_err("invalid approver after publication");
        assert!(after.contains(*code), "{after}");
        assert_eq!(
            after.replace("approver_list v3", "approver_list v2"),
            *before
        );
        assert_eq!(store.status(&id).await, "open");
        assert_eq!(store.graph().await, graph);
        assert_eq!(store.definitions().await, definitions);
        assert_eq!(store.approvals().await, approvals);
    }
    let removed = store
        .approve(second(), &id, &contract, "outcome", "clerk")
        .await
        .expect_err("the newest list removed this approver");
    assert!(removed.contains("role_not_held"), "{removed}");
    assert!(removed.contains("approver_list v3"), "{removed}");
    assert_eq!(store.status(&id).await, "open");
    assert_eq!(store.graph().await, graph);
    assert_eq!(store.definitions().await, definitions);
    assert_eq!(store.approvals().await, approvals);

    let recovered = store
        .approve(approver(), &id, &contract, "outcome", "clerk")
        .await
        .expect("valid approver recovers the published proposal");
    assert_eq!(recovered["already_published"], true, "{recovered}");
    assert_eq!(recovered["written"], false, "{recovered}");
    assert_eq!(recovered["already_approved"], true, "{recovered}");
    assert_eq!(recovered["approved"], true, "{recovered}");
    assert_eq!(recovered["published"], published["published"]);
    assert_eq!(recovered["review"], json!({"sent": true}), "{recovered}");
    assert!(
        recovered["graph"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["status"] == "written")),
        "{recovered}"
    );
    assert!(!store.graph().await.contains("missing"));
    assert_ne!(store.status(&id).await, "open");
    assert_eq!(store.definitions().await, definitions);
    assert_eq!(store.approvals().await, approvals);
}

// A kg review that approves first applies the note and publishes nothing; approve then publishes.
#[tokio::test]
async fn a_kg_review_first_publishes_nothing_and_approve_then_publishes() {
    let (store, id) = proposed_store().await;
    store
        .call(second(), "review", json!({"id": id, "decision": "approve"}))
        .await;
    assert_ne!(store.status(&id).await, "open");
    assert_eq!(store.definitions().await, 0);
    let published = approve_all(&store, &id).await;
    assert_eq!(published["published"]["version"], 1, "{published}");
    assert_eq!(published["review"], Value::Null, "{published}");
    assert!(store.definitions().await > 0);
}

// A23.1: kg's cleanup archives applied proposals as well as rejected ones. A proposal a kg review
// approved first and the cleanup then archived is read as applied from kg's event log: it is not
// closed, and approve still publishes from it. Control: a rejection the cleanup archives is read
// as rejected and stays closed.
#[tokio::test]
async fn an_applied_proposal_kg_archived_still_publishes() {
    let (store, id) = proposed_store().await;
    store
        .call(second(), "review", json!({"id": id, "decision": "approve"}))
        .await;
    store.archive(&id).await;
    let contract = store.contract(&id).await;
    assert_eq!(contract["proposal"]["status"], "applied", "{contract}");
    assert_eq!(contract["proposal"]["closed"], false, "{contract}");
    let published = approve_all(&store, &id).await;
    assert_eq!(published["published"]["version"], 1, "{published}");
    assert_eq!(published["review"], Value::Null, "{published}");
    assert!(store.definitions().await > 0);
    assert!(store.graph().await.contains("permit-filing"));

    let (store, id) = proposed_store().await;
    let contract = store.contract(&id).await;
    store
        .call(
            caller("reviewer-v", TYPES, &[]),
            "review",
            json!({"id": id, "decision": "reject"}),
        )
        .await;
    store.archive(&id).await;
    let read = store.contract(&id).await;
    assert_eq!(read["proposal"]["status"], "rejected", "{read}");
    assert_eq!(read["proposal"]["closed"], true, "{read}");
    let closed = store
        .approve(approver(), &id, &contract, "outcome", "clerk")
        .await
        .expect_err("rejected");
    assert!(closed.contains("proposal_closed"), "{closed}");
    assert_eq!(store.approvals().await, 0);
    assert_eq!(store.definitions().await, 0);
    assert!(!store.graph().await.contains("permit-filing"));
}

// A withdrawn proposal is refused as proposal_closed and the type's graph is unchanged; its
// contract still reads the candidate, marked closed.
#[tokio::test]
async fn a_withdrawn_proposal_is_closed_and_publishes_nothing() {
    let (store, id) = proposed_store().await;
    let contract = store.contract(&id).await;
    store.call(proposer(), "withdraw", json!({"id": id})).await;
    let closed = store
        .approve(approver(), &id, &contract, "outcome", "clerk")
        .await
        .expect_err("withdrawn");
    assert!(closed.contains("proposal_closed"), "{closed}");
    assert_eq!(store.approvals().await, 0);
    assert_eq!(store.definitions().await, 0);
    assert!(!store.graph().await.contains("permit-filing"));
    let read = store.contract(&id).await;
    assert_eq!(read["proposal"]["closed"], true, "{read}");
    assert_eq!(read["proposal"]["status"], "withdrawn", "{read}");
    assert_eq!(part_names(&read), part_names(&contract));
}

// A rejection that lands after the publishing unit and before the settling review leaves the
// version published; approve answers with it, writes no row and sends no review, and the
// contract over the proposal still reads.
#[tokio::test]
async fn a_rejection_after_the_publish_leaves_the_version_published() {
    let (store, id) = proposed_store().await;
    let sources = store.sources(&id).await;
    assert!(
        sources
            .as_array()
            .is_some_and(|sources| !sources.is_empty()),
        "{sources}"
    );
    store.gate.stop_review.store(true, Ordering::SeqCst);
    approve_all(&store, &id).await;
    store.gate.stop_review.store(false, Ordering::SeqCst);
    store
        .call(
            caller("reviewer-v", TYPES, &[]),
            "review",
            json!({"id": id, "decision": "reject"}),
        )
        .await;
    assert_eq!(store.status(&id).await, "rejected");
    let definitions = store.definitions().await;
    let approvals = store.approvals().await;
    let contract = store.contract(&id).await;
    assert_eq!(contract["published_from_proposal"], true, "{contract}");
    assert_eq!(contract["approved"], true, "{contract}");
    let answered = store
        .approve(approver(), &id, &contract, "outcome", "clerk")
        .await
        .expect("the published version");
    assert_eq!(answered["already_published"], true, "{answered}");
    assert_eq!(answered["written"], false, "{answered}");
    assert_eq!(answered["approved"], true, "{answered}");
    assert_eq!(answered["review"], Value::Null, "{answered}");
    assert_eq!(store.definitions().await, definitions);
    assert_eq!(store.approvals().await, approvals);
    // The version's sources are still read from the change set, which the rejection leaves.
    assert_eq!(store.sources(&id).await, sources);
}

// A23.1: two approvals that complete one proposal at once. The publish check and the from-proposal
// check are inside the unit, so one publishes and the other answers with that version, writing
// no row, rather than refusing type_published. The other's row was never written, so its reply
// says it was not approved already, and that the version is approved.
#[tokio::test]
async fn two_approvals_completing_one_proposal_at_once_publish_it_once() {
    let (store, id) = proposed_store().await;
    let contract = store.contract(&id).await;
    store
        .approve(approver(), &id, &contract, "slot:applicant", "clerk")
        .await
        .expect("slot approved");
    let (one, two) = tokio::join!(
        store.approve(approver(), &id, &contract, "outcome", "clerk"),
        store.approve(second(), &id, &contract, "outcome", "clerk"),
    );
    let replies = [one.expect("the first"), two.expect("the second")];
    let publishing: Vec<&Value> = replies
        .iter()
        .filter(|reply| reply["already_published"] != true)
        .collect();
    assert_eq!(publishing.len(), 1, "{replies:?}");
    assert_eq!(publishing[0]["written"], true, "{replies:?}");
    let answered = replies
        .iter()
        .find(|reply| reply["already_published"] == true)
        .unwrap_or_else(|| panic!("one answered with the version: {replies:?}"));
    assert_eq!(answered["written"], false, "{replies:?}");
    assert_eq!(answered["already_approved"], false, "{replies:?}");
    assert_eq!(answered["approved"], true, "{replies:?}");
    assert_eq!(answered["published"], publishing[0]["published"]);
    assert_eq!(store.approvals().await, 2);
}

fn sign_off(version: i64, roles: Option<&[&str]>) -> Value {
    let mut type_ = json!({"id": "sign-off", "version": version, "slots": [{"name": "clerk"}],
        "steps": [{"name": "sign", "by": "clerk", "outcome": true}]});
    if let Some(roles) = roles {
        type_["approvers"] = json!({"slot:clerk": roles, "outcome": roles});
    }
    json!({"operation_types": [type_]})
}

async fn signed_off(store: &Store, who: RequestIdentity, version: i64) -> Value {
    store
        .call(
            who,
            "operation.contract",
            json!({"type": "sign-off", "version": version}),
        )
        .await
}

async fn approve_published(
    store: &Store,
    who: RequestIdentity,
    contract: &Value,
    part: &str,
    role: &str,
) -> Result<Value, String> {
    store
        .dispatch(
            who,
            "operation.approve",
            json!({"type": "sign-off", "version": contract["version"], "part": part,
                "part_digest": part_of(contract, part)["digest"], "role": role}),
        )
        .await
}

// A21.3, A21.4 and A25.3 over published versions: a row counts where its digest matches, its role
// is allowed and its actor is not the version's author.
#[tokio::test]
async fn approvals_of_a_published_type_count_by_digest_role_and_author() {
    let store = Store::new();
    store
        .call(
            proposer(),
            "operation.define",
            json!({"document": sign_off(1, Some(&["auditor"]))}),
        )
        .await;
    store
        .list(
            1,
            json!([{"actor": APPROVER, "roles": ["auditor"]}, {"actor": PROPOSER, "roles": ["auditor"]}]),
        )
        .await
        .expect("approver list");
    let v1 = signed_off(&store, approver(), 1).await;
    assert_eq!(v1["author"], PROPOSER, "{v1}");
    assert_eq!(v1["approved"], false, "{v1}");

    // The actor that published the version is refused whatever its role.
    let author = approve_published(&store, proposer(), &v1, "outcome", "auditor")
        .await
        .expect_err("the author");
    assert!(author.contains("approver_is_author"), "{author}");
    // A version not yet published is approved through its proposal.
    let unpublished = store
        .refused(
            approver(),
            "operation.approve",
            json!({"type": "sign-off", "version": 9, "part": "outcome",
                "part_digest": part_of(&v1, "outcome")["digest"], "role": "auditor"}),
        )
        .await;
    assert!(unpublished.contains("proposal_required"), "{unpublished}");
    assert_eq!(store.approvals().await, 0);

    let approved = approve_published(&store, approver(), &v1, "outcome", "auditor")
        .await
        .expect("approved");
    assert_eq!(approved["written"], true, "{approved}");
    assert_eq!(approved["approved"], false, "{approved}");
    let v1 = signed_off(&store, approver(), 1).await;
    assert_eq!(
        part_of(&v1, "outcome")["approvals"][0]["actor"],
        APPROVER,
        "{v1}"
    );
    assert_eq!(part_of(&v1, "slot:clerk")["approvals"], json!([]), "{v1}");

    // A later list that drops the role leaves the row counted and refuses the next approval.
    store
        .list(2, json!([{"actor": APPROVER, "roles": ["clerk"]}]))
        .await
        .expect("list v2");
    let v1_later = signed_off(&store, approver(), 1).await;
    assert_eq!(
        part_of(&v1_later, "outcome")["approvals"],
        part_of(&v1, "outcome")["approvals"]
    );
    let dropped = approve_published(&store, approver(), &v1, "slot:clerk", "auditor")
        .await
        .expect_err("a role the newest list no longer gives");
    assert!(dropped.contains("role_not_held"), "{dropped}");

    // A new version that changes only the approving roles keeps every digest; the row whose role
    // it no longer allows is listed with reason role.
    store
        .call(
            proposer(),
            "operation.define",
            json!({"document": sign_off(2, Some(&["manager"]))}),
        )
        .await;
    let v2 = signed_off(&store, approver(), 2).await;
    for part in ["outcome", "slot:clerk"] {
        assert_eq!(
            part_of(&v2, part)["digest"],
            part_of(&v1, part)["digest"],
            "{part}"
        );
    }
    assert_eq!(part_of(&v2, "outcome")["approvals"], json!([]), "{v2}");
    assert_eq!(
        part_of(&v2, "outcome")["approvals_not_allowed"][0]["reason"],
        "role",
        "{v2}"
    );
    assert_eq!(
        part_of(&v2, "outcome")["approvals_not_allowed"][0]["version"],
        1,
        "{v2}"
    );

    // An actor that approved a part of version 1 and then publishes version 3 keeping it: the row
    // is listed for version 3 with reason author and still counts for version 1.
    store
        .call(
            approver(),
            "operation.define",
            json!({"document": sign_off(3, Some(&["auditor"]))}),
        )
        .await;
    let v3 = signed_off(&store, second(), 3).await;
    assert_eq!(v3["author"], APPROVER, "{v3}");
    assert_eq!(part_of(&v3, "outcome")["approvals"], json!([]), "{v3}");
    assert_eq!(
        part_of(&v3, "outcome")["approvals_not_allowed"][0]["reason"],
        "author",
        "{v3}"
    );
    let v1_again = signed_off(&store, second(), 1).await;
    assert_eq!(
        part_of(&v1_again, "outcome")["approvals"][0]["actor"],
        APPROVER,
        "{v1_again}"
    );
}

// A21.4: a version with no approvers lists each part with empty approvals, and approve refuses
// every actor for it.
#[tokio::test]
async fn a_version_with_no_approvers_is_never_approved() {
    let store = Store::new();
    store
        .call(
            proposer(),
            "operation.define",
            json!({"document": sign_off(1, None)}),
        )
        .await;
    store
        .list(1, json!([{"actor": APPROVER, "roles": ["auditor"]}]))
        .await
        .expect("approver list");
    let v1 = signed_off(&store, approver(), 1).await;
    assert_eq!(part_names(&v1), vec!["outcome", "slot:clerk"]);
    for part in v1["parts"].as_array().expect("parts") {
        assert_eq!(part["approvals"], json!([]), "{part}");
        assert_eq!(part["approvers"], json!([]), "{part}");
    }
    let refused = approve_published(&store, approver(), &v1, "outcome", "auditor")
        .await
        .expect_err("no role is allowed");
    assert!(refused.contains("role_not_allowed"), "{refused}");
    assert_eq!(store.approvals().await, 0);
}

/// `operation.conform` as the office calls it, naming its namespace: a declared verb, it reads the
/// proposal kept in the types namespace beside the office's operation.
async fn conform(store: &Store, params: Value) -> Result<Value, String> {
    store.dispatch(office(), "operation.conform", params).await
}

// conform reads an operation against a proposal's candidate as the proposal's measure read it, and
// against the version published from it once there is one (A15.8, A23.1).
#[tokio::test]
async fn conform_reads_a_proposal_as_its_measure_read_it() {
    let store = Store::new();
    office_setup(&store).await;
    let key = office_operation(&store, &["submit"]).await;
    let proposed = store
        .call(
            proposer(),
            "operation.propose",
            json!({"goal": GOAL, "trace": key, "type": "permit-filing",
                "approvers": {"slot:applicant": ["clerk"], "outcome": ["clerk"]}}),
        )
        .await;
    let id = proposed["proposal"]
        .as_str()
        .unwrap_or_else(|| panic!("proposal id in {proposed}"))
        .to_owned();
    let measured = &proposed["measure"]["operations"][0];
    let operation = measured["operation"]
        .as_str()
        .unwrap_or_else(|| panic!("a measured operation in {proposed}"))
        .to_owned();
    let read = conform(&store, json!({"operation": operation, "proposal": id}))
        .await
        .expect("conform over the proposal");
    assert_eq!(read["departures"], measured["departures"], "{read}");
    assert_eq!(read["pinned"], false, "{read}");
    assert_eq!(read["type"]["id"], "permit-filing");
    assert_eq!(read["type"]["published_from_proposal"], false);
    assert_eq!(read["type"]["proposal"]["closed"], false);
    let refused = conform(
        &store,
        json!({"operation": operation, "proposal": id, "type_namespace": TYPES}),
    )
    .await
    .expect_err("type_namespace is not given with proposal");
    assert!(refused.contains("type_namespace"), "{refused}");
    // A type or a version beside the proposal is refused, not passed over.
    for named in [
        json!({"operation": operation, "proposal": id, "type": "permit-filing"}),
        json!({"operation": operation, "proposal": id, "version": 1}),
    ] {
        let shown = named.to_string();
        let refused = conform(&store, named)
            .await
            .expect_err(&format!("refused: {shown}"));
        assert!(
            refused.contains("proposal is not given with type or version"),
            "{refused}"
        );
    }

    store
        .list(
            1,
            json!([{"actor": APPROVER, "roles": ["clerk"]}, {"actor": SECOND, "roles": ["clerk"]}]),
        )
        .await
        .expect("approver list");
    approve_all(&store, &id).await;
    let published = conform(&store, json!({"operation": operation, "proposal": id}))
        .await
        .expect("conform over the published proposal");
    assert_eq!(
        published["type"]["published_from_proposal"], true,
        "{published}"
    );
    assert_eq!(published["type"]["namespace"], TYPES);
    assert_eq!(published["departures"], read["departures"], "{published}");
}
