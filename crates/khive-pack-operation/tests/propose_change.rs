//! `operation.propose` from a change (ADR-222 A37.1 call 2, A37.2, A37.3, A37.5) against an
//! in-memory store: a later version of a published type, its diff and measure, the approval of
//! its removed parts, and its refusals.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::{SqlStatement, SqlValue};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "filing-types";
const OFFICE: &str = "office-2";
const PROPOSER: &str = "type-author";
const APPROVER: &str = "approver-z";
const SECOND: &str = "approver-w";
const D0: &str = "2030-01-01T00:00:00Z";
const D1: &str = "2030-01-02T00:00:00Z";
const D2: &str = "2030-01-03T00:00:00Z";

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
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(PROPOSER.to_owned()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder)
            .expect("the operation pack and the packs it requires are discovered");
        let registry = builder.build().expect("registry");
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .expect("pack schema installation");
        runtime.install_edge_rules(registry.all_edge_rules());
        Self { registry, runtime }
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

    async fn count(&self, sql: &str, params: Vec<SqlValue>) -> i64 {
        let mut reader = self.runtime.sql().reader().await.expect("sql reader");
        let row = reader
            .query_row(SqlStatement::new(sql, params))
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
            .expect("a count row");
        row.i64("count").expect("count")
    }

    /// The rows of every table a refused call could write, and the kg proposals listed.
    async fn written(&self) -> (i64, i64, i64, usize) {
        let proposals = self
            .call(
                approver(),
                "list",
                json!({"kind": "proposal", "actor": "*", "limit": 500}),
            )
            .await;
        (
            self.count("SELECT COUNT(*) AS count FROM operation_proposals", vec![])
                .await,
            self.count("SELECT COUNT(*) AS count FROM operation_approvals", vec![])
                .await,
            self.count(
                "SELECT COUNT(*) AS count FROM operation_definitions WHERE namespace = ?1",
                vec![SqlValue::Text(TYPES.to_owned())],
            )
            .await,
            proposals["items"].as_array().map_or(0, Vec::len),
        )
    }

    async fn propose(&self, change: Value, extra: Value) -> Result<Value, String> {
        let mut params = json!({"type": "sign-off", "change": change});
        if let Value::Object(extra) = extra {
            for (name, value) in extra {
                params[name.as_str()] = value;
            }
        }
        self.dispatch(proposer(), "operation.propose", params).await
    }

    async fn proposed(&self, change: Value) -> (String, Value) {
        let reply = self
            .propose(change, json!({}))
            .await
            .unwrap_or_else(|e| panic!("propose: {e}"));
        let id = reply["proposal"]
            .as_str()
            .unwrap_or_else(|| panic!("proposal id in {reply}"))
            .to_owned();
        (id, reply)
    }

    async fn contract(&self, id: &str) -> Value {
        self.call(approver(), "operation.contract", json!({"proposal": id}))
            .await
    }

    async fn published(&self, version: i64) -> Value {
        self.call(
            approver(),
            "operation.contract",
            json!({"type": "sign-off", "version": version}),
        )
        .await
    }

    /// `who` approves `part` at `digest` in `role`, through `proposal` when one is given.
    #[allow(clippy::too_many_arguments)]
    async fn approve(
        &self,
        who: RequestIdentity,
        version: i64,
        proposal: Option<&str>,
        part: &str,
        digest: &Value,
        role: &str,
    ) -> Result<Value, String> {
        let mut params = json!({"type": "sign-off", "version": version, "part": part,
            "part_digest": digest, "role": role});
        if let Some(proposal) = proposal {
            params["proposal"] = json!(proposal);
        }
        self.dispatch(who, "operation.approve", params).await
    }

    /// The approver approves each named part of the published version 1.
    async fn approve_base(&self, parts: &[&str]) {
        let v1 = self.published(1).await;
        for part in parts {
            self.approve(
                approver(),
                1,
                None,
                part,
                &part_of(&v1, part)["digest"],
                "auditor",
            )
            .await
            .unwrap_or_else(|e| panic!("{part} of v1: {e}"));
        }
    }

    /// An operation of the office opened with sign-off version 1, holding `items`. The office has
    /// approved no version, so the open names version 1 and `unapproved`.
    async fn operation(&self, items: Value) -> String {
        let opened = self
            .call(
                office(),
                "operation.open",
                json!({"type": "sign-off", "version": 1, "unapproved": true}),
            )
            .await;
        let operation = opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned();
        self.record(&operation, items).await;
        operation
    }

    async fn record(&self, operation: &str, items: Value) {
        self.call(
            office(),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await;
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

fn removed_of<'a>(contract: &'a Value, name: &str) -> &'a Value {
    contract["removed"]
        .as_array()
        .unwrap_or_else(|| panic!("removed in {contract}"))
        .iter()
        .find(|part| part["part"] == json!(name))
        .unwrap_or_else(|| panic!("removed part {name} in {contract}"))
}

fn diff_of<'a>(reply: &'a Value, name: &str) -> &'a Value {
    reply["diff"]
        .as_array()
        .unwrap_or_else(|| panic!("diff in {reply}"))
        .iter()
        .find(|part| part["part"] == json!(name))
        .unwrap_or_else(|| panic!("diff of {name} in {reply}"))
}

fn person(key: &str) -> Value {
    json!({"kind": "person", "key": key})
}

fn bind(key: &str, slot: &str, who: &str) -> Value {
    json!({"kind": "binding", "key": key, "slot": slot, "identity": person(who),
        "observed_at": D0})
}

fn act(key: &str, step: &str, at: &str) -> Value {
    json!({"kind": "act", "key": key, "step": step, "observed_at": at})
}

/// The sign-off type, version left out: a clerk signs (the outcome), with a reviewer who checks,
/// after the signature when `check_after_sign`, and a requirement that the parcel number is
/// stated. Every part is approved by an auditor.
fn sign_off(reviewer: bool, requirement: bool, check_after_sign: bool) -> Value {
    let mut slots = vec![json!({"name": "clerk"})];
    let mut steps = vec![json!({"name": "sign", "by": "clerk", "outcome": true})];
    let mut approvers = json!({"slot:clerk": ["auditor"], "outcome": ["auditor"]});
    if reviewer {
        slots.push(json!({"name": "reviewer"}));
        let mut check = json!({"name": "check", "by": "reviewer"});
        if check_after_sign {
            check["after"] = json!(["sign"]);
        }
        steps.push(check);
        approvers["slot:reviewer"] = json!(["auditor"]);
    }
    let mut type_ = json!({"id": "sign-off", "slots": slots, "steps": steps});
    if requirement {
        type_["requirements"] = json!([{"name": "parcel", "level": "soft",
            "resolved_by": "clerk",
            "holds": [{"fact": {"field": "parcel number", "present": true}}]}]);
        approvers["requirement:parcel"] = json!(["auditor"]);
    }
    type_["approvers"] = approvers;
    type_
}

/// A store with the form that declares the parcel number where the type is defined, sign-off
/// version 1, and an approver list giving the approver the auditor and manager roles and the
/// second approver the auditor role.
async fn base_store() -> Store {
    let store = Store::new();
    store
        .call(
            proposer(),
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
    let mut v1 = sign_off(true, true, false);
    v1["version"] = json!(1);
    store
        .call(
            proposer(),
            "operation.define",
            json!({"document": {"operation_types": [v1]}}),
        )
        .await;
    store
        .call(
            proposer(),
            "operation.define",
            json!({"document": {"approver_list": {"version": 1, "approvers": [
                {"actor": APPROVER, "roles": ["auditor", "manager"]},
                {"actor": SECOND, "roles": ["auditor"]}
            ]}}}),
        )
        .await;
    store
}

/// Whether an operation conforms to a version as `conform` reads it.
async fn conforms(store: &Store, operation: &str, version: Value) -> bool {
    let mut params = version;
    params["operation"] = json!(operation);
    let read = store
        .call(office(), "operation.conform", params.clone())
        .await;
    read["departures"]
        .as_array()
        .unwrap_or_else(|| panic!("departures of {params}: {read}"))
        .is_empty()
}

// A37.2, A37.3, A37.5: the proposal stores its base, the diff by part and the measure, whose five
// comparison counts add up to the population and agree with conform read operation by operation.
#[tokio::test]
async fn a_later_version_stores_its_base_its_diff_and_its_measure() {
    let store = base_store().await;
    let both_steps = store
        .operation(json!([
            bind("b-c", "clerk", "c1"),
            bind("b-r", "reviewer", "r1"),
            act("sign", "sign", D1),
            act("check", "check", D2)
        ]))
        .await;
    let signed = store
        .operation(json!([bind("b-c", "clerk", "c2"), act("sign", "sign", D1)]))
        .await;
    let bound = store.operation(json!([bind("b-c", "clerk", "c3")])).await;
    let operations = [both_steps, signed, bound];

    let (id, reply) = store.proposed(sign_off(false, true, false)).await;
    let v1 = store.published(1).await;
    assert_eq!(reply["version"], 2, "{reply}");
    assert_eq!(reply["base_version"], 1, "{reply}");
    assert!(reply["base_digest"].is_string(), "{reply}");
    assert_eq!(reply["base_digest"], v1["digest"], "{reply} {v1}");
    let stored = store
        .count(
            "SELECT COUNT(*) AS count FROM operation_proposals WHERE proposal_id = ?1 AND version = 2 AND base_version = 1 AND base_digest = ?2 AND goal IS NULL",
            vec![
                SqlValue::Text(id.clone()),
                SqlValue::Text(reply["base_digest"].as_str().expect("digest").to_owned()),
            ],
        )
        .await;
    assert_eq!(stored, 1);
    let held = store.call(approver(), "get", json!({"id": id})).await;
    let note = &held["changeset"]["note"]["properties"]["operation_proposal"];
    assert_eq!(note["base_version"], 1, "{held}");
    assert_eq!(note["measure"], reply["measure"], "{held}");

    // The diff by part: the reviewer's slot part is removed, naming its slot and step.
    let removed = diff_of(&reply, "slot:reviewer");
    assert_eq!(removed["change"], "removed", "{reply}");
    assert_eq!(removed["slots"]["removed"], json!(["reviewer"]), "{reply}");
    assert_eq!(removed["steps"]["removed"], json!(["check"]), "{reply}");
    for part in ["slot:clerk", "outcome", "requirement:parcel"] {
        assert_eq!(
            diff_of(&reply, part)["change"],
            "unchanged",
            "{part}: {reply}"
        );
    }
    // Unchanged parts keep their digests.
    let contract = store.contract(&id).await;
    for part in ["slot:clerk", "outcome", "requirement:parcel"] {
        assert_eq!(
            part_of(&contract, part)["digest"],
            part_of(&v1, part)["digest"],
            "{part}"
        );
    }

    // The measure agrees with conform read on each operation against each version.
    let measure = &reply["measure"];
    assert_eq!(measure["operations"], 3, "{measure}");
    let mut expected = [0usize; 4];
    for operation in &operations {
        let base = conforms(&store, operation, json!({"type": "sign-off", "version": 1})).await;
        let proposed = conforms(&store, operation, json!({"proposal": id})).await;
        expected[match (base, proposed) {
            (true, true) => 0,
            (false, true) => 1,
            (true, false) => 2,
            (false, false) => 3,
        }] += 1;
    }
    let comparison = &measure["comparison"];
    assert_eq!(
        [
            comparison["both"].as_u64(),
            comparison["proposed_only"].as_u64(),
            comparison["base_only"].as_u64(),
            comparison["neither"]["count"].as_u64(),
            comparison["not_measured"].as_u64(),
        ],
        [expected[0], expected[1], expected[2], expected[3], 0].map(|count| Some(count as u64)),
        "{measure}"
    );
    // The operation with the reviewer's act conforms to the base only.
    assert!(expected[2] >= 1, "{measure}");
    let by_trace: u64 = comparison["neither"]["by_trace"]
        .as_array()
        .expect("by_trace")
        .iter()
        .map(|entry| entry["count"].as_u64().expect("count"))
        .sum();
    assert_eq!(by_trace, expected[3] as u64, "{measure}");
    for side in ["base", "proposed"] {
        let counts = &measure[side]["counts"];
        assert_eq!(
            counts["conform"].as_u64().unwrap() + counts["depart"].as_u64().unwrap(),
            counts["measured"].as_u64().unwrap(),
            "{side}: {measure}"
        );
    }
    // No operation id or value is in the measure.
    let shown = measure.to_string();
    for held in operations
        .iter()
        .map(String::as_str)
        .chain(["c1", "c2", "c3", "r1"])
    {
        assert!(!shown.contains(held), "{held} in {shown}");
    }
}

// A37.2, A37.9: a removed part is approved by its own row only. The base is approved part by part,
// the proposal removes the requirement, and approvals of every part of the proposed version leave
// it unpublished until the removal is approved.
#[tokio::test]
async fn a_removal_publishes_only_once_its_own_approval_counts() {
    let store = base_store().await;
    store
        .operation(json!([bind("b-c", "clerk", "c1"), act("sign", "sign", D1)]))
        .await;
    store
        .approve_base(&[
            "slot:clerk",
            "slot:reviewer",
            "outcome",
            "requirement:parcel",
        ])
        .await;
    let v1 = store.published(1).await;

    // The approvers member names only parts of the proposed version.
    let mut naming_removed = sign_off(true, false, false);
    naming_removed["approvers"]["requirement:parcel"] = json!(["auditor"]);
    let refused = store
        .propose(naming_removed, json!({}))
        .await
        .expect_err("a member naming a removed part");
    assert!(refused.contains("approver_part_unknown"), "{refused}");

    let (id, _) = store.proposed(sign_off(true, false, false)).await;
    let contract = store.contract(&id).await;
    let mut names: Vec<&str> = contract["parts"]
        .as_array()
        .expect("parts")
        .iter()
        .map(|part| part["part"].as_str().expect("part name"))
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        ["outcome", "slot:clerk", "slot:reviewer"],
        "{contract}"
    );
    for part in ["outcome", "slot:clerk", "slot:reviewer"] {
        assert_eq!(
            part_of(&contract, part)["approvals"][0]["actor"],
            APPROVER,
            "the base version's approval counts for {part}: {contract}"
        );
    }
    let removed = removed_of(&contract, "requirement:parcel");
    assert_eq!(
        removed["digest"],
        part_of(&v1, "requirement:parcel")["digest"],
        "{contract}"
    );
    assert_eq!(
        removed["approvals"],
        json!([]),
        "an approval of the part is not one of its removal: {contract}"
    );
    assert_eq!(contract["approved"], false, "{contract}");

    // Every part of the proposed version approved again leaves it unpublished.
    let before = store.written().await;
    let again = store
        .approve(
            second(),
            2,
            Some(&id),
            "slot:clerk",
            &part_of(&contract, "slot:clerk")["digest"],
            "auditor",
        )
        .await
        .expect("slot approved");
    assert_eq!(again["published"], Value::Null, "{again}");
    assert_eq!(again["approved"], false, "{again}");
    assert_eq!(store.written().await.2, before.2, "nothing is published");

    // The removal takes a role the base version allows for the part, at its base digest.
    let not_allowed = store
        .approve(
            approver(),
            2,
            Some(&id),
            "requirement:parcel",
            &removed["digest"],
            "manager",
        )
        .await
        .expect_err("a role the base does not allow");
    assert!(not_allowed.contains("role_not_allowed"), "{not_allowed}");
    let mismatch = store
        .approve(
            approver(),
            2,
            Some(&id),
            "requirement:parcel",
            &part_of(&v1, "slot:clerk")["digest"],
            "auditor",
        )
        .await
        .expect_err("another digest");
    assert!(mismatch.contains("part_digest_mismatch"), "{mismatch}");

    let published = store
        .approve(
            approver(),
            2,
            Some(&id),
            "requirement:parcel",
            &removed["digest"],
            "auditor",
        )
        .await
        .expect("the removal approved");
    assert!(!published["published"].is_null(), "{published}");
    let v2 = store.published(2).await;
    assert!(
        !v2["parts"]
            .as_array()
            .expect("parts")
            .iter()
            .any(|part| part["part"] == "requirement:parcel"),
        "{v2}"
    );
}

// A37.2, removal rows: remove a part, publish, and add it back unchanged. The
// removal row carries the part's digest, and it is no approval of the part added back.
#[tokio::test]
async fn a_removal_approval_is_no_approval_of_the_part_added_back() {
    let store = base_store().await;
    store
        .operation(json!([bind("b-c", "clerk", "c1"), act("sign", "sign", D1)]))
        .await;
    store
        .approve_base(&["slot:clerk", "outcome", "requirement:parcel"])
        .await;
    let v1 = store.published(1).await;
    let (id, _) = store.proposed(sign_off(false, true, false)).await;
    let contract = store.contract(&id).await;
    let removed = removed_of(&contract, "slot:reviewer");
    let published = store
        .approve(
            approver(),
            2,
            Some(&id),
            "slot:reviewer",
            &removed["digest"],
            "auditor",
        )
        .await
        .expect("the removal approved");
    assert!(!published["published"].is_null(), "{published}");

    let (id, reply) = store.proposed(sign_off(true, true, false)).await;
    assert_eq!(reply["version"], 3, "{reply}");
    assert_eq!(
        diff_of(&reply, "slot:reviewer")["change"],
        "added",
        "{reply}"
    );
    let contract = store.contract(&id).await;
    let added = part_of(&contract, "slot:reviewer");
    assert_eq!(added["digest"], part_of(&v1, "slot:reviewer")["digest"]);
    assert_eq!(added["approvals"], json!([]), "{contract}");
    assert_eq!(contract["removed"], json!([]), "{contract}");
    assert_eq!(contract["approved"], false, "{contract}");
}

// A37.9: approving only the changed part publishes; the unchanged parts count the base version's
// approvals.
#[tokio::test]
async fn approving_only_the_changed_part_publishes() {
    let store = base_store().await;
    store
        .operation(json!([bind("b-c", "clerk", "c1"), act("sign", "sign", D1)]))
        .await;
    store
        .approve_base(&["slot:clerk", "outcome", "requirement:parcel"])
        .await;
    let (id, reply) = store.proposed(sign_off(true, true, true)).await;
    let changed = diff_of(&reply, "slot:reviewer");
    assert_eq!(changed["change"], "changed", "{reply}");
    assert_eq!(changed["steps"]["changed"], json!(["check"]), "{reply}");
    for part in ["slot:clerk", "outcome", "requirement:parcel"] {
        assert_eq!(
            diff_of(&reply, part)["change"],
            "unchanged",
            "{part}: {reply}"
        );
    }
    let contract = store.contract(&id).await;
    assert_eq!(contract["removed"], json!([]), "{contract}");
    assert_eq!(contract["approved"], false, "{contract}");
    let published = store
        .approve(
            approver(),
            2,
            Some(&id),
            "slot:reviewer",
            &part_of(&contract, "slot:reviewer")["digest"],
            "auditor",
        )
        .await
        .expect("the changed part approved");
    assert!(!published["published"].is_null(), "{published}");
    assert_eq!(store.published(2).await["approved"], true);
}

// A37.3, A37.9: of two proposals from one base the first to publish wins; the other is refused
// base_version_stale inside approve and writes no row, and a stale base_version at propose is
// refused the same way.
#[tokio::test]
async fn a_second_proposal_from_the_same_base_is_stale_once_the_first_publishes() {
    let store = base_store().await;
    store
        .operation(json!([bind("b-c", "clerk", "c1"), act("sign", "sign", D1)]))
        .await;
    store
        .approve_base(&[
            "slot:clerk",
            "slot:reviewer",
            "outcome",
            "requirement:parcel",
        ])
        .await;
    let (first, _) = store.proposed(sign_off(true, true, true)).await;
    let (later, _) = store.proposed(sign_off(true, false, false)).await;
    let first_contract = store.contract(&first).await;
    store
        .approve(
            approver(),
            2,
            Some(&first),
            "slot:reviewer",
            &part_of(&first_contract, "slot:reviewer")["digest"],
            "auditor",
        )
        .await
        .expect("the first publishes");
    let later_contract = store.contract(&later).await;
    let before = store.written().await;
    let stale = store
        .approve(
            approver(),
            2,
            Some(&later),
            "requirement:parcel",
            &removed_of(&later_contract, "requirement:parcel")["digest"],
            "auditor",
        )
        .await
        .expect_err("the base moved");
    assert!(stale.contains("base_version_stale"), "{stale}");
    assert_eq!(store.written().await, before);

    let refused = store
        .propose(sign_off(true, false, false), json!({"base_version": 1}))
        .await
        .expect_err("a stale base_version");
    assert!(refused.contains("base_version_stale"), "{refused}");
    assert_eq!(store.written().await, before);
}

// A37.1, A37.2, A37.5, A37.8: each refusal writes nothing.
#[tokio::test]
async fn the_change_refusals_write_nothing() {
    let store = base_store().await;
    let before = store.written().await;
    let refusals: Vec<(Value, Value, &str)> = vec![
        (
            json!({"id": "absent", "slots": [{"name": "clerk"}],
                "steps": [{"name": "sign", "by": "clerk", "outcome": true}]}),
            json!({"type": "absent"}),
            "type_not_published",
        ),
        (
            sign_off(true, false, false),
            json!({"base_version": 2}),
            "base_version_stale",
        ),
        (
            sign_off(true, false, false),
            json!({"base_version": 0}),
            "base_version_stale",
        ),
        (
            {
                let mut change = sign_off(true, false, false);
                change["version"] = json!(3);
                change
            },
            json!({}),
            "invalid_version",
        ),
        (sign_off(true, true, false), json!({}), "no_change"),
        (
            {
                let mut change = sign_off(true, true, false);
                change["version"] = json!(2);
                change
            },
            json!({}),
            "no_change",
        ),
        (
            sign_off(true, false, false),
            json!({"label": "no-such-check"}),
            "label_not_check",
        ),
        (
            sign_off(true, false, false),
            json!({"population": []}),
            "population_empty",
        ),
        // No operation is typed to sign-off yet.
        (sign_off(true, false, false), json!({}), "population_empty"),
        (
            {
                let mut change = sign_off(true, false, false);
                change["id"] = json!("other");
                change
            },
            json!({}),
            "the whole type",
        ),
        (
            sign_off(true, false, false),
            json!({"goal": "zoning permit"}),
            "goal and change",
        ),
    ];
    for (change, extra, code) in refusals {
        let shown = format!("{change} {extra}");
        let refused = store
            .propose(change, extra)
            .await
            .expect_err(&format!("{code}: {shown}"));
        assert!(refused.contains(code), "{code}: {refused}");
        assert_eq!(store.written().await, before, "{code} wrote nothing");
    }
}

// A37.3, A37.9: the same call is proposal_repeated while the first is open, and after it is
// rejected until a record is added to an operation of the population; a withdrawn one does not
// refuse, and the same measure twice gives the same counts.
#[tokio::test]
async fn the_same_change_is_repeated_until_the_population_moves() {
    let store = base_store().await;
    let operation = store
        .operation(json!([bind("b-c", "clerk", "c1"), act("sign", "sign", D1)]))
        .await;
    let (first, reply) = store.proposed(sign_off(true, false, false)).await;
    let repeated = store
        .propose(sign_off(true, false, false), json!({}))
        .await
        .expect_err("the first is open");
    assert!(repeated.contains("proposal_repeated"), "{repeated}");

    // Withdrawn, it does not refuse, and the same measure gives the same counts.
    store
        .call(
            proposer(),
            "withdraw",
            json!({"id": first, "rationale": "measured again"}),
        )
        .await;
    let (second_id, again) = store.proposed(sign_off(true, false, false)).await;
    assert_eq!(again["measure"], reply["measure"]);
    assert_eq!(
        again["counted"]["evidence_digest"],
        reply["counted"]["evidence_digest"]
    );

    store
        .call(
            second(),
            "review",
            json!({"id": second_id, "decision": "reject"}),
        )
        .await;
    let rejected = store
        .propose(sign_off(true, false, false), json!({}))
        .await
        .expect_err("rejected over the same records");
    assert!(rejected.contains("proposal_repeated"), "{rejected}");

    store
        .record(&operation, json!([bind("b-r", "reviewer", "r1")]))
        .await;
    let (_, taken) = store.proposed(sign_off(true, false, false)).await;
    assert_ne!(
        taken["counted"]["evidence_digest"],
        reply["counted"]["evidence_digest"]
    );
}

// A37.5, A37.9: the population is what the caller reads. An operation in a namespace the caller
// does not read is not in it, and naming one refuses the call.
#[tokio::test]
async fn the_population_is_the_operations_the_caller_reads() {
    let store = base_store().await;
    let read = store
        .operation(json!([bind("b-c", "clerk", "c1"), act("sign", "sign", D1)]))
        .await;
    let elsewhere = caller("preparer-9", "office-9", &[TYPES]);
    let opened = store
        .call(
            elsewhere,
            "operation.open",
            json!({"type": "sign-off", "version": 1, "unapproved": true}),
        )
        .await;
    let unread = opened["operation_id"].as_str().expect("id").to_owned();

    let (_, reply) = store.proposed(sign_off(true, false, false)).await;
    assert_eq!(reply["measure"]["operations"], 1, "{reply}");
    assert_eq!(reply["counted"]["population"], 1, "{reply}");

    let before = store.written().await;
    let refused = store
        .propose(
            sign_off(true, false, true),
            json!({"population": [read, unread]}),
        )
        .await
        .expect_err("an operation the caller does not read");
    assert!(
        refused.contains("not found") || refused.contains("not_found"),
        "{refused}"
    );
    assert_eq!(store.written().await, before);
}
