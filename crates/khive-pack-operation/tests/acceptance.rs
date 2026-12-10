//! The operation pack's acceptance cases, run against an in-memory store.
//!
//! The fixture is a joint filing: a preparer requests it, every applicant signs, the preparer
//! submits it unless it goes through the online channel, and the office issues it. Types are
//! published with an explicit namespace; operations are opened in the default write namespace by
//! a caller who can read the types.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use khive_pack_operation::OperationPack;
use khive_runtime::{
    AllowAllGate, Gate, GateDecision, GateError, GateRef, GateRequest, KhiveRuntime, PackRegistry,
    RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "filing-types";
const PREPARER: &str = "preparer-1";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

/// A caller: who it is and, when it names one, the single namespace it reads and writes.
#[derive(Clone)]
struct Caller {
    identity: RequestIdentity,
    explicit: Option<&'static str>,
}

fn who(actor: &str, explicit: Option<&'static str>, visible: &[&str]) -> Caller {
    Caller {
        identity: RequestIdentity {
            namespace: explicit.unwrap_or("local").to_owned(),
            actor_id: Some(actor.to_owned()),
            visible_namespaces: visible.iter().map(|ns| (*ns).to_owned()).collect(),
            ..Default::default()
        },
        explicit,
    }
}

/// Publishes and reads the types, and sees nothing else.
fn author() -> Caller {
    who("type-author", Some(TYPES), &[])
}

/// Writes operations in the default namespace and reads the types.
fn office() -> Caller {
    who(PREPARER, None, &[TYPES])
}

fn with_namespace(caller: &Caller, mut params: Value) -> Value {
    if let (Some(namespace), Value::Object(map)) = (caller.explicit, &mut params) {
        map.insert("namespace".to_owned(), json!(namespace));
    }
    params
}

#[derive(Debug, Default)]
struct FormsDispatchCounter {
    calls: AtomicUsize,
}

impl Gate for FormsDispatchCounter {
    fn check(&self, request: &GateRequest) -> Result<GateDecision, GateError> {
        if request.verb.starts_with("forms.") {
            self.calls.fetch_add(1, Ordering::Relaxed);
        }
        AllowAllGate.check(request)
    }
}

impl Store {
    fn new() -> Self {
        Self::with_gate(Arc::new(AllowAllGate))
    }

    fn with_gate(gate: GateRef) -> Self {
        let packs = vec![
            "kg".to_owned(),
            "forms".to_owned(),
            OperationPack::NAME.to_owned(),
        ];
        let runtime = KhiveRuntime::new(RuntimeConfig {
            db_path: None,
            packs: packs.clone(),
            actor_id: Some(PREPARER.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(PREPARER.to_owned()));
        builder.with_gate(gate);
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

    async fn call(&self, caller: Caller, verb: &str, params: Value) -> Value {
        let params = with_namespace(&caller, params);
        self.registry
            .dispatch_with_identity(verb, params.clone(), Some(caller.identity))
            .await
            .unwrap_or_else(|e| panic!("{verb} {params}: {e}"))
    }

    async fn refused(&self, caller: Caller, verb: &str, params: Value) -> String {
        let params = with_namespace(&caller, params);
        match self
            .registry
            .dispatch_with_identity(verb, params.clone(), Some(caller.identity))
            .await
        {
            Ok(reply) => panic!("{verb} {params} was accepted: {reply}"),
            Err(error) => error.to_string(),
        }
    }

    async fn defined(&self) -> Value {
        let document: Value =
            serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
        self.call(author(), "operation.define", json!({"document": document}))
            .await
    }

    /// A defined type and an operation opened with two applicants, the office and the preparer.
    async fn opened(&self) -> String {
        self.defined().await;
        let opened = self
            .call(
                office(),
                "operation.open",
                json!({
                    "type": "joint-filing",
                    "bindings": {
                        "applicant": [person("a1"), person("a2")],
                        "office": {"kind": "office", "key": "registry"},
                        "preparer": person(PREPARER),
                    }
                }),
            )
            .await;
        opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    }

    async fn record(&self, operation: &str, items: Value) -> Value {
        self.call(
            office(),
            "operation.record",
            json!({"operation": operation, "items": items}),
        )
        .await
    }

    async fn frontier(&self, operation: &str, extra: Value) -> Value {
        let mut params = json!({"operation": operation});
        if let Value::Object(extra) = extra {
            params.as_object_mut().expect("object").extend(extra);
        }
        self.call(office(), "operation.frontier", params).await
    }
}

fn person(key: &str) -> Value {
    json!({"kind": "person", "key": key})
}

fn act(key: &str, step: &str, identity: Option<&str>) -> Value {
    let mut item = json!({"kind": "act", "key": key, "step": step});
    if let Some(identity) = identity {
        item["identity"] = person(identity);
    }
    item
}

fn items_of<'a>(frontier: &'a Value, kind: &str) -> Vec<&'a Value> {
    frontier["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["kind"] == kind)
        .collect()
}

fn status<'a>(frontier: &'a Value, step: &str) -> &'a Value {
    &frontier["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|row| row["step"] == step)
        .unwrap_or_else(|| panic!("step {step} in {frontier}"))["status"]
}

#[tokio::test]
async fn one_signature_of_two_leaves_the_other_owed_and_the_submission_blocked() {
    let store = Store::new();
    let operation = store.opened().await;
    store
        .record(
            &operation,
            json!([
                act("request-1", "request", None),
                act("sign-a1", "sign", Some("a1"))
            ]),
        )
        .await;
    let frontier = store.frontier(&operation, json!({})).await;

    let owed = items_of(&frontier, "act_owed");
    assert!(frontier.get("conditions").is_none(), "{frontier}");
    assert_eq!(owed.len(), 1, "{frontier}");
    assert_eq!(owed[0]["step"], "sign");
    assert_eq!(owed[0]["identity"]["key"], "a2");
    assert_eq!(owed[0]["quantifier"], "all_of");
    assert_eq!(
        owed[0]["supplier"],
        json!({"slot": "applicant", "identity": person("a2")})
    );

    let blocked = items_of(&frontier, "act_blocked");
    let submit = blocked
        .iter()
        .find(|item| item["step"] == "submit")
        .unwrap_or_else(|| panic!("submit is blocked: {frontier}"));
    assert_eq!(
        submit["waits_on"],
        json!([{"step": "sign", "suppliers": [{"slot": "applicant", "identity": person("a2")}]}])
    );
    assert_eq!(status(&frontier, "request"), "done");
    assert_eq!(status(&frontier, "sign"), "owed");
    assert_eq!(status(&frontier, "submit"), "blocked");
    assert_eq!(frontier["complete"], false);

    // The second applicant's group holds what is owed of them and what waits on them.
    let group = frontier["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .find(|group| group["supplier"]["identity"]["key"] == "a2")
        .unwrap_or_else(|| panic!("a group for a2: {frontier}"));
    let steps: Vec<&Value> = group["items"]
        .as_array()
        .expect("group items")
        .iter()
        .map(|item| &item["step"])
        .collect();
    assert_eq!(steps, vec!["sign", "submit"]);
    assert!(
        !frontier["groups"]
            .as_array()
            .expect("groups")
            .iter()
            .any(|group| group["supplier"]["identity"]["key"] == "a1"),
        "the applicant who signed owes nothing: {frontier}"
    );

    // Grouped by slot, the applicants share one group.
    let by_slot = store.frontier(&operation, json!({"group_by": "by"})).await;
    assert!(by_slot["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .any(|group| group["supplier"] == json!({"slot": "applicant"})));
}

#[tokio::test]
async fn the_online_channel_skips_the_submission_and_the_office_owes_the_issue() {
    let store = Store::new();
    let operation = store.opened().await;
    store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "channel", "field": "channel", "value": "online"},
                act("request-1", "request", None),
                act("sign-a1", "sign", Some("a1")),
                act("sign-a2", "sign", Some("a2")),
            ]),
        )
        .await;
    let frontier = store.frontier(&operation, json!({})).await;

    assert!(
        !frontier["items"]
            .as_array()
            .expect("items")
            .iter()
            .any(|item| item["step"] == "submit"),
        "submit is not asked: {frontier}"
    );
    assert_eq!(status(&frontier, "submit"), "bypassed");
    let owed = items_of(&frontier, "act_owed");
    assert_eq!(owed.len(), 1, "{frontier}");
    assert_eq!(owed[0]["step"], "issue");
    assert_eq!(owed[0]["by"], "office");
    assert_eq!(owed[0]["identity"]["key"], "registry");
    assert_eq!(
        frontier["not_asked"],
        json!({"count": 1, "steps": [{"step": "submit", "reason": "skipped", "rule": 0, "alternative": 0, "identity": person(PREPARER)}]})
    );

    store
        .record(
            &operation,
            json!([{"kind": "act", "key": "issue-1", "step": "issue", "identity": {"kind": "office", "key": "registry"}}]),
        )
        .await;
    let done = store.frontier(&operation, json!({})).await;
    assert_eq!(done["complete"], true, "{done}");
    assert_eq!(done["items"], json!([]));
}

#[tokio::test]
async fn activation_reports_the_first_holding_alternative_and_its_fact_record() {
    let store = Store::new();
    let citation = "Filing handbook §4";
    let document = json!({"operation_types": [{
        "id": "filing-review", "version": 1, "slots": [{"name": "clerk"}],
        "steps": [
            {"name": "review", "by": "clerk", "outcome": true},
            {"name": "file", "by": "clerk"}
        ],
        "rules": [{"step": "review", "action": "activate", "citation": citation, "when": [
            [{"fact": {"field": "letter", "present": true}}],
            [{"fact": {"field": "notice", "present": true}}]
        ]}]
    }]});
    let published = store
        .call(author(), "operation.define", json!({"document": document}))
        .await;
    let digest = published["published"][0]["digest"]
        .as_str()
        .expect("type digest");

    for (fields, alternative, witness) in [
        (&["letter"][..], 0, 0),
        (&["notice"][..], 1, 0),
        // The first declared alternative wins even when its record arrives last.
        (&["notice", "letter"][..], 0, 1),
    ] {
        let opened = store
            .call(
                office(),
                "operation.open",
                json!({"type": "filing-review", "bindings": {"clerk": person(PREPARER)}}),
            )
            .await;
        let operation = opened["operation_id"].as_str().expect("operation id");
        let facts: Vec<Value> = fields
            .iter()
            .map(|field| json!({"kind": "fact", "key": field, "field": field, "value": true}))
            .collect();
        let recorded = store.record(operation, json!(facts)).await;
        let sequence = recorded["recorded"][witness]["sequence"]
            .as_i64()
            .expect("fact sequence");
        let expected = json!({"rule": citation, "alternative": alternative, "records": [sequence]});
        let frontier = store.frontier(operation, json!({})).await;
        assert_eq!(frontier["type"]["digest"], digest);
        let steps = frontier["steps"]
            .as_array()
            .expect("steps")
            .iter()
            .collect();
        for rows in [steps, items_of(&frontier, "act_owed")] {
            let review = rows
                .iter()
                .find(|row| row["step"] == "review")
                .expect("review");
            assert_eq!(review["activated"], expected, "{fields:?}: {frontier}");
            let file = rows.iter().find(|row| row["step"] == "file").expect("file");
            assert!(file.get("activated").is_none(), "{fields:?}: {frontier}");
        }
    }
}

#[tokio::test]
async fn named_condition_partitions_applicants_and_cites_activation_records() {
    let store = Store::new();
    let note = "Checked against the register at intake.";
    let document = json!({"operation_types": [{
        "id": "application-review", "version": 1,
        "slots": [{"name": "applicant", "repeats": true}, {"name": "clerk"}],
        "steps": [{"name": "sign", "by": "applicant", "quantifier": "all_of", "outcome": true}],
        "conditions": [
            {"name": "on-register", "note": note, "holds": [
                {"fact": {"field": "listed", "slot": "applicant", "equals": true}}
            ]},
            {"name": "office-open", "holds": [{"fact": {"field": "open", "slot": "clerk", "equals": true}}]},
            {"name": "eligible", "holds": [
                {"condition": {"name": "on-register"}}, {"condition": {"name": "office-open"}}
            ]},
            {"name": "paused", "holds": [{"fact": {"field": "pause", "present": true}}]}
        ],
        "rules": [{"step": "sign", "action": "activate", "citation": "Intake rule 2",
            "when": [[{"condition": {"name": "eligible"}}]],
            "unless": [[{"condition": {"name": "paused"}}]]}]
    }]});
    store
        .call(author(), "operation.define", json!({"document": document}))
        .await;
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({
                "type": "application-review", "bindings": {
                    "applicant": [person("z"), person("a")], "clerk": person(PREPARER)
                }
            }),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let before = store.frontier(operation, json!({})).await;
    let conditions = before["conditions"].as_array().expect("conditions");
    let names: Vec<_> = conditions
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["on-register", "office-open", "eligible", "paused"]);
    assert_eq!(conditions[0]["note"], note);
    assert_eq!(conditions[0]["slot"], "applicant");
    assert_eq!(
        conditions[0]["not_held_for"],
        json!([person("z"), person("a")])
    );
    assert_eq!(conditions[1]["held"], false);
    assert!(items_of(&before, "act_owed").is_empty(), "{before}");

    let receipt = store.record(operation, json!([
        {"kind": "fact", "key": "office-opens", "field": "open", "identity": person(PREPARER), "value": true},
        {"kind": "fact", "key": "listed-a", "field": "listed", "identity": person("a"), "value": true}
    ])).await;
    let frontier = store.frontier(operation, json!({})).await;
    for index in [0, 2] {
        let condition = &frontier["conditions"][index];
        assert_eq!(condition["slot"], "applicant", "{condition}");
        assert_eq!(condition["held_for"], json!([person("a")]), "{condition}");
        assert_eq!(
            condition["not_held_for"],
            json!([person("z")]),
            "{condition}"
        );
    }
    assert_eq!(frontier["conditions"][1]["held"], true);
    let owed = items_of(&frontier, "act_owed");
    assert_eq!(owed.len(), 1, "{frontier}");
    assert_eq!(owed[0]["identity"], person("a"));
    let evidence = json!({"rule": "Intake rule 2", "alternative": 0, "records": [
        receipt["recorded"][0]["sequence"].as_i64().unwrap(),
        receipt["recorded"][1]["sequence"].as_i64().unwrap()
    ]});
    assert_eq!(owed[0]["activated"], evidence);
    assert_eq!(frontier["steps"][0]["activated"], evidence);

    store.record(operation, json!([
        {"kind": "fact", "key": "listed-z", "field": "listed", "identity": person("z"), "value": true},
        {"kind": "fact", "key": "pause-intake", "field": "pause", "value": true}
    ])).await;
    let paused = store.frontier(operation, json!({})).await;
    assert_eq!(
        paused["conditions"][2]["held_for"],
        json!([person("z"), person("a")])
    );
    assert_eq!(paused["conditions"][2]["not_held_for"], json!([]));
    assert_eq!(paused["conditions"][3]["held"], true);
    assert!(items_of(&paused, "act_owed").is_empty(), "{paused}");
}

#[tokio::test]
async fn nested_requirement_condition_reports_missing_and_stale_source_facts() {
    let store = Store::new();
    store
        .load_fields("REGISTER", &[("lien status", "text"), ("receipt", "text")])
        .await;
    let document = json!({"operation_types": [{
        "id": "lien-review", "version": 1, "slots": [{"name": "clerk"}],
        "steps": [{"name": "read register", "by": "clerk", "outcome": true,
            "produces": [{"field": "lien status", "class": "read"}]}],
        "conditions": [
            {"name": "clear", "holds": [{"fact": {"field": "lien status", "equals": "clear"}}]},
            {"name": "file-ready", "holds": [
                {"condition": {"name": "clear"}}, {"fact": {"field": "receipt", "equals": "filed"}}
            ]}
        ],
        "requirements": [{"name": "registry-check", "level": "soft", "resolved_by": "clerk",
            "holds": [{"condition": {"name": "file-ready"}}], "max_age": {"lien status": "P30D"}}]
    }]});
    store
        .call(author(), "operation.define", json!({"document": document}))
        .await;
    let opened = store
        .call(office(), "operation.open", json!({"type": "lien-review"}))
        .await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    store
        .record(
            operation,
            json!([
                {"kind": "fact", "key": "register-read", "field": "lien status", "value": "clear",
                 "observed_at": "2030-01-01T09:00:00Z"},
                {"kind": "fact", "key": "receipt-filed", "field": "receipt", "value": "filed",
                 "observed_at": "2030-02-03T09:00:00Z"}
            ]),
        )
        .await;
    let absent = store
        .frontier(operation, json!({"as_of": "2029-12-31T09:00:00Z"}))
        .await;
    let unknown = items_of(&absent, "requirement_unknown");
    assert_eq!(unknown.len(), 1, "{absent}");
    assert_eq!(
        unknown[0]["looks_for"],
        json!([{"field": "lien status"}, {"field": "receipt"}])
    );
    assert!(items_of(&absent, "fact_stale").is_empty());
    assert!(items_of(&absent, "requirement_unmet").is_empty());

    let old = store
        .frontier(operation, json!({"as_of": "2030-02-01T09:00:00Z"}))
        .await;
    let unknown = items_of(&old, "requirement_unknown");
    assert_eq!(unknown.len(), 1, "{old}");
    assert_eq!(unknown[0]["looks_for"], json!([{"field": "receipt"}]));
    let stale = items_of(&old, "fact_stale");
    assert_eq!(stale.len(), 1, "{old}");
    assert_eq!(stale[0]["requirement"], "registry-check");
    assert_eq!(stale[0]["field"], "lien status");
    assert_eq!(stale[0]["observed_at"], "2030-01-01T09:00:00.000000Z");
    assert_eq!(stale[0]["max_age"], "P30D");
    assert_eq!(
        stale[0]["refreshed_by"],
        json!([{"step": "read register", "by": "clerk"}])
    );
    assert_eq!(old["conditions"][0]["held"], true);
    assert_eq!(old["conditions"][1]["held"], false);
    assert!(items_of(&old, "requirement_unmet").is_empty());

    let filed = store
        .frontier(operation, json!({"as_of": "2030-02-04T09:00:00Z"}))
        .await;
    assert_eq!(filed["conditions"][1]["held"], true);
    assert!(items_of(&filed, "requirement_unknown").is_empty());
    assert!(items_of(&filed, "requirement_unmet").is_empty());
    assert_eq!(items_of(&filed, "fact_stale"), stale);
}

async fn open_rule_case(store: &Store, operation_type: Value, bindings: Value) -> String {
    let id = &operation_type["id"];
    store
        .call(
            author(),
            "operation.define",
            json!({"document": {"operation_types": [operation_type]}}),
        )
        .await;
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({"type": id, "bindings": bindings}),
        )
        .await;
    opened["operation_id"]
        .as_str()
        .expect("operation id")
        .to_owned()
}

#[tokio::test]
async fn skip_and_activation_gate_hold_while_hold_precedes_require() {
    let store = Store::new();
    store.load_fields("APPROVAL", &[("approval", "text")]).await;
    let operation = open_rule_case(&store, json!({
        "id": "priority-review", "version": 1, "slots": [{"name": "clerk"}],
        "steps": [{"name": "intake", "by": "clerk"},
                  {"name": "issue", "by": "clerk", "after": ["intake"], "outcome": true}],
        "requirements": [{"name": "approved", "level": "hard", "resolved_by": "clerk",
            "holds": [{"fact": {"field": "approval", "equals": "yes"}}]}],
        "rules": [
            {"step": "issue", "action": "require", "requirement": "approved", "citation": "approval needed"},
            {"step": "issue", "action": "hold", "owner": "reviewer", "citation": "review objection",
             "when": [[{"fact": {"field": "objection", "present": true}}]]},
            {"step": "issue", "action": "hold", "owner": "deputy", "citation": "later hold",
             "when": [[{"fact": {"field": "objection", "present": true}}]]},
            {"step": "issue", "action": "activate", "citation": "review opened",
             "when": [[{"fact": {"field": "opened", "present": true}}]]},
            {"step": "issue", "action": "skip",
             "when": [[{"fact": {"field": "withdrawn", "present": true}}]]}
        ]
    }), json!({"clerk": person(PREPARER)})).await;
    let objection = store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "objection", "field": "objection", "value": true}
            ]),
        )
        .await;
    let assert_unasked = |frontier: &Value, reason: &str| {
        assert_eq!(status(frontier, "issue"), "bypassed", "{frontier}");
        let rows = frontier["not_asked"]["steps"]
            .as_array()
            .expect("not asked steps");
        assert_eq!(rows.len(), 1, "{frontier}");
        assert_eq!(rows[0]["step"], "issue");
        assert_eq!(rows[0]["reason"], reason);
        assert!(rows[0].get("held_by").is_none());
        assert!(frontier["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["step"] != "issue"));
    };
    assert_unasked(
        &store.frontier(&operation, json!({})).await,
        "not_activated",
    );

    let opened = store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "opened", "field": "opened", "value": true}
            ]),
        )
        .await;
    let frontier = store
        .frontier(&operation, json!({"group_by": "supplier"}))
        .await;
    let blocked = items_of(&frontier, "act_blocked");
    assert_eq!(blocked.len(), 1, "{frontier}");
    let issue = blocked[0];
    assert_eq!(issue["step"], "issue");
    assert_eq!(status(&frontier, "issue"), "blocked");
    assert_eq!(
        issue["held_by"],
        json!({"rule": "review objection", "alternative": 0,
        "records": [objection["recorded"][0]["sequence"].as_i64().unwrap()], "owner": "reviewer"})
    );
    assert!(issue.get("required_by").is_none(), "{issue}");
    assert_eq!(
        items_of(&frontier, "requirement_unknown").len(),
        1,
        "{frontier}"
    );
    assert_eq!(
        issue["activated"],
        json!({"rule": "review opened", "alternative": 0,
        "records": [opened["recorded"][0]["sequence"].as_i64().unwrap()]})
    );
    let clerk = json!({"slot": "clerk", "identity": person(PREPARER)});
    assert_eq!(
        issue["waits_on"],
        json!([{"step": "intake", "suppliers": [clerk]}])
    );
    for supplier in [clerk, json!({"owner": "reviewer"})] {
        assert!(
            frontier["groups"]
                .as_array()
                .unwrap()
                .iter()
                .any(|group| group["supplier"] == supplier
                    && group["items"].as_array().unwrap().contains(issue)),
            "{supplier}: {frontier}"
        );
    }

    store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "withdrawn", "field": "withdrawn", "value": true}
            ]),
        )
        .await;
    assert_unasked(&store.frontier(&operation, json!({})).await, "skipped");
}

#[tokio::test]
async fn a_hold_is_lifted_only_by_an_observation_produced_by_its_owner() {
    let store = Store::new();
    let operation = open_rule_case(
        &store,
        json!({
            "id": "owner-hold", "version": 1,
            "slots": [{"name": "clerk"}, {"name": "owner"}, {"name": "other"}],
            "status_words": ["released"],
            "steps": [{"name": "issue", "by": "clerk", "outcome": true}],
            "rules": [{"step": "issue", "action": "hold", "owner": "owner",
                "when": [[{"fact": {"field": "paused", "present": true}}]],
                "unless": [[{"observation": {"word": "released", "by": "owner"}}]]}]
        }),
        json!({"clerk": person(PREPARER), "owner": person("owner-1"), "other": person("other-1")}),
    )
    .await;
    store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "pause", "field": "paused", "value": true}
            ]),
        )
        .await;
    let frontier = store
        .frontier(&operation, json!({"as_of": "2030-01-03T00:00:00Z"}))
        .await;
    assert_eq!(status(&frontier, "issue"), "blocked", "{frontier}");
    let blocked = items_of(&frontier, "act_blocked");
    assert_eq!(blocked.len(), 1, "{frontier}");
    assert_eq!(blocked[0]["held_by"]["owner"], "owner");

    // The same clerk records both people's observations. Free text does not name the producer.
    store
        .record(
            &operation,
            json!([
                {"kind": "observation", "key": "unattributed-release", "word": "released",
                    "producer": "person:owner-1", "identity": person("owner-1"),
                    "observed_at": "2030-01-01T00:00:00Z"}
            ]),
        )
        .await;
    let frontier = store
        .frontier(&operation, json!({"as_of": "2030-01-03T00:00:00Z"}))
        .await;
    assert_eq!(status(&frontier, "issue"), "blocked", "{frontier}");
    let blocked = items_of(&frontier, "act_blocked");
    assert_eq!(blocked.len(), 1, "{frontier}");
    assert_eq!(blocked[0]["held_by"]["owner"], "owner");

    store.record(&operation, json!([
        {"kind": "observation", "key": "other-release", "word": "released",
            "producer": "other", "by": person("other-1"), "observed_at": "2030-01-01T00:00:00Z"}
    ])).await;
    let frontier = store
        .frontier(&operation, json!({"as_of": "2030-01-03T00:00:00Z"}))
        .await;
    assert_eq!(status(&frontier, "issue"), "blocked", "{frontier}");
    let blocked = items_of(&frontier, "act_blocked");
    assert_eq!(blocked.len(), 1, "{frontier}");
    assert_eq!(blocked[0]["held_by"]["owner"], "owner");

    store.record(&operation, json!([
        {"kind": "observation", "key": "owner-release", "word": "released",
            "by": person("owner-1"), "producer": "other", "observed_at": "2030-01-02T00:00:00Z"}
    ])).await;
    let frontier = store
        .frontier(&operation, json!({"as_of": "2030-01-03T00:00:00Z"}))
        .await;
    assert_eq!(status(&frontier, "issue"), "owed", "{frontier}");
    assert_eq!(items_of(&frontier, "act_owed").len(), 1, "{frontier}");

    let header = store
        .call(office(), "operation.get", json!({"id": operation}))
        .await;
    assert_eq!(header["latest"]["by"], person("owner-1"));
    let listed = store.call(office(), "operation.list", json!({})).await;
    assert!(
        listed["headers"].as_array().unwrap().contains(&header),
        "{listed}"
    );
    let exported = store
        .call(
            office(),
            "operation.export_records",
            json!({"ids": [operation]}),
        )
        .await;
    let records = exported["operations"][0]["records"].as_array().unwrap();
    for (key, identity) in [
        ("other-release", person("other-1")),
        ("owner-release", person("owner-1")),
    ] {
        let record = records.iter().find(|r| r["caller_key"] == key).unwrap();
        assert_eq!(record["payload"]["by"], identity);
        assert_eq!(record["recorded_by"], PREPARER);
    }
}

#[tokio::test]
async fn an_observation_producer_matches_the_bound_kind_and_key_separately() {
    let store = Store::new();
    let operation = open_rule_case(
        &store,
        json!({
            "id": "owner-hold-collision", "version": 1,
            "slots": [{"name": "clerk"}, {"name": "owner"}],
            "status_words": ["released"],
            "steps": [{"name": "issue", "by": "clerk", "outcome": true}],
            "rules": [{"step": "issue", "action": "hold", "owner": "owner",
                "when": [[{"fact": {"field": "paused", "present": true}}]],
                "unless": [[{"observation": {"word": "released", "by": "owner"}}]]}]
        }),
        json!({"clerk": person(PREPARER), "owner": person("dept:boss")}),
    )
    .await;
    store
        .record(
            &operation,
            json!([{"kind": "fact", "key": "pause", "field": "paused", "value": true}]),
        )
        .await;
    // A producer whose kind and key join to the bound identity's text is refused at record,
    // so it cannot release the hold.
    let error = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [
                {"kind": "observation", "key": "other-release", "word": "released",
                    "producer": "registry", "by": {"kind": "person:dept", "key": "boss"},
                    "observed_at": "2030-01-01T00:00:00Z"}
            ]}),
        )
        .await;
    assert!(
        error.contains("identity kind must not contain ':'"),
        "{error}"
    );
    let frontier = store
        .frontier(&operation, json!({"as_of": "2030-01-03T00:00:00Z"}))
        .await;
    assert_eq!(status(&frontier, "issue"), "blocked", "{frontier}");
    assert_eq!(items_of(&frontier, "act_blocked").len(), 1, "{frontier}");

    store
        .record(
            &operation,
            json!([
                {"kind": "observation", "key": "owner-release", "word": "released",
                    "producer": "registry", "by": {"kind": "person", "key": "dept:boss", "label": "Owner"},
                    "observed_at": "2030-01-02T00:00:00Z"}
            ]),
        )
        .await;
    let frontier = store
        .frontier(&operation, json!({"as_of": "2030-01-03T00:00:00Z"}))
        .await;
    assert_eq!(status(&frontier, "issue"), "owed", "{frontier}");
    assert_eq!(items_of(&frontier, "act_owed").len(), 1, "{frontier}");
}

#[tokio::test]
async fn an_observation_producer_identity_needs_a_kind_and_key() {
    let store = Store::new();
    let operation = open_rule_case(
        &store,
        json!({
            "id": "validate-observation", "version": 1,
            "slots": [{"name": "clerk"}], "status_words": ["released"],
            "steps": [{"name": "issue", "by": "clerk", "outcome": true}]
        }),
        json!({"clerk": person(PREPARER)}),
    )
    .await;
    for by in [
        json!({"key": "a"}),
        json!({"kind": "person"}),
        json!({"kind": "", "key": "a"}),
        json!({"kind": "person", "key": " "}),
        json!("person:a"),
    ] {
        let refusal = store
            .refused(
                office(),
                "operation.record",
                json!({
                    "operation": operation, "items": [{"kind": "observation", "key": "release",
                        "word": "released", "producer": "registry", "by": by,
                        "observed_at": "2030-01-01T00:00:00Z"}]
                }),
            )
            .await;
        assert!(refusal.contains("items[0].by"), "{refusal}");
    }
}

#[tokio::test]
async fn an_observation_without_by_keeps_its_existing_effect() {
    let store = Store::new();
    let operation = open_rule_case(
        &store,
        json!({
            "id": "unrestricted-hold", "version": 1,
            "slots": [{"name": "clerk"}, {"name": "owner"}],
            "status_words": ["released"],
            "steps": [{"name": "issue", "by": "clerk", "outcome": true}],
            "rules": [{"step": "issue", "action": "hold", "owner": "owner",
                "when": [[{"fact": {"field": "paused", "present": true}}]],
                "unless": [[{"observation": {"word": "released"}}]]}]
        }),
        json!({"clerk": person(PREPARER), "owner": person("owner-1")}),
    )
    .await;
    store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "pause", "field": "paused", "value": true}
            ]),
        )
        .await;
    let frontier = store
        .frontier(&operation, json!({"as_of": "2030-01-03T00:00:00Z"}))
        .await;
    assert_eq!(status(&frontier, "issue"), "blocked", "{frontier}");
    let blocked = items_of(&frontier, "act_blocked");
    assert_eq!(blocked.len(), 1, "{frontier}");
    assert_eq!(blocked[0]["held_by"]["owner"], "owner");
    store
        .call(
            who("person:other", None, &[TYPES]),
            "operation.record",
            json!({
                "operation": operation, "items": [{"kind": "observation", "key": "other-release",
                    "word": "released", "producer": "other", "observed_at": "2030-01-01T00:00:00Z"}]
            }),
        )
        .await;
    let frontier = store
        .frontier(&operation, json!({"as_of": "2030-01-03T00:00:00Z"}))
        .await;
    assert_eq!(status(&frontier, "issue"), "owed", "{frontier}");
    assert_eq!(items_of(&frontier, "act_owed").len(), 1, "{frontier}");
}

#[tokio::test]
async fn a_when_observation_can_be_restricted_to_a_slot() {
    let store = Store::new();
    let operation = open_rule_case(
        &store,
        json!({
            "id": "owner-pause", "version": 1,
            "slots": [{"name": "clerk"}, {"name": "owner"}],
            "status_words": ["paused"],
            "steps": [{"name": "issue", "by": "clerk", "outcome": true}],
            "rules": [{"step": "issue", "action": "hold", "owner": "owner",
                "when": [[{"observation": {"word": "paused", "by": "owner"}}]]}]
        }),
        json!({"clerk": person(PREPARER), "owner": person("owner-1")}),
    )
    .await;
    store.call(who("person:other", None, &[TYPES]), "operation.record", json!({
        "operation": operation, "items": [{"kind": "observation", "key": "other-pause",
            "word": "paused", "producer": "person:owner-1", "observed_at": "2030-01-01T00:00:00Z"}]
    })).await;
    let frontier = store
        .frontier(&operation, json!({"as_of": "2030-01-03T00:00:00Z"}))
        .await;
    assert_eq!(status(&frontier, "issue"), "owed", "{frontier}");
    assert_eq!(items_of(&frontier, "act_owed").len(), 1, "{frontier}");
    store
        .call(
            who("person:owner-1", None, &[TYPES]),
            "operation.record",
            json!({
                "operation": operation, "items": [{"kind": "observation", "key": "owner-pause",
                    "word": "paused", "by": person("owner-1"), "producer": "other", "observed_at": "2030-01-02T00:00:00Z"}]
            }),
        )
        .await;
    let frontier = store
        .frontier(&operation, json!({"as_of": "2030-01-03T00:00:00Z"}))
        .await;
    assert_eq!(status(&frontier, "issue"), "blocked", "{frontier}");
    let blocked = items_of(&frontier, "act_blocked");
    assert_eq!(blocked.len(), 1, "{frontier}");
    assert_eq!(blocked[0]["held_by"]["owner"], "owner");
}

#[tokio::test]
async fn an_unbound_required_singleton_reads_skip_and_activation_and_never_hold() {
    let store = Store::new();
    let operation = open_rule_case(&store, json!({
        "id": "unbound-review", "version": 1, "slots": [{"name": "clerk", "required": true}],
        "steps": [{"name": "review", "by": "clerk", "outcome": true}],
        "rules": [
            {"step": "review", "action": "activate", "when": [[{"fact": {"field": "opened", "present": true}}]]},
            {"step": "review", "action": "hold", "owner": "reviewer",
             "when": [[{"fact": {"field": "released", "present": false}}]]},
            {"step": "review", "action": "skip",
             "when": [[{"fact": {"field": "withdrawn", "present": true}}]]}
        ]
    }), json!({})).await;
    let assert_unasked = |frontier: &Value, reason: &str| {
        assert_eq!(status(frontier, "review"), "bypassed", "{frontier}");
        let rows = frontier["not_asked"]["steps"]
            .as_array()
            .expect("not asked steps");
        assert_eq!(rows.len(), 1, "{frontier}");
        assert_eq!(rows[0]["step"], "review");
        assert_eq!(rows[0]["reason"], reason);
        assert!(rows[0].get("held_by").is_none());
        assert_eq!(frontier["items"], json!([]), "{frontier}");
    };
    assert_unasked(
        &store.frontier(&operation, json!({})).await,
        "not_activated",
    );

    store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "opened", "field": "opened", "value": true}
            ]),
        )
        .await;
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(status(&frontier, "review"), "held", "{frontier}");
    assert_eq!(
        frontier["items"],
        json!([{"kind": "slot_unbound", "slot": "clerk",
        "supplier": {"opener": PREPARER}, "holds_steps": ["review"]}])
    );
    assert_eq!(frontier["not_asked"], json!({"count": 0, "steps": []}));
    assert!(frontier["steps"][0].get("held_by").is_none());

    store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "withdrawn", "field": "withdrawn", "value": true}
            ]),
        )
        .await;
    assert_unasked(&store.frontier(&operation, json!({})).await, "skipped");
}

#[tokio::test]
async fn a_require_rule_reads_completion_of_a_later_declared_step() {
    let store = Store::new();
    let operation = open_rule_case(&store, json!({
        "id": "receipt-check", "version": 1, "slots": [{"name": "clerk"}],
        "steps": [{"name": "issue", "by": "clerk", "outcome": true}, {"name": "verify", "by": "clerk"}],
        "requirements": [{"name": "verified", "level": "hard", "resolved_by": "clerk",
            "holds": [{"step": {"name": "verify", "done": true}}]}],
        "rules": [{"step": "issue", "action": "require", "requirement": "verified"}]
    }), json!({"clerk": person(PREPARER)})).await;
    let before = store.frontier(&operation, json!({})).await;
    let blocked = items_of(&before, "act_blocked");
    assert_eq!(blocked.len(), 1, "{before}");
    assert_eq!(blocked[0]["step"], "issue");
    assert_eq!(blocked[0]["required_by"]["requirement"], "verified");
    assert_eq!(
        blocked[0]["required_by"]["items"][0]["kind"],
        "requirement_unmet"
    );
    assert_eq!(status(&before, "verify"), "owed");

    store
        .record(&operation, json!([act("verify-1", "verify", None)]))
        .await;
    let after = store.frontier(&operation, json!({})).await;
    assert_eq!(status(&after, "verify"), "done");
    assert_eq!(status(&after, "issue"), "owed");
    let owed = items_of(&after, "act_owed");
    assert_eq!(owed.len(), 1, "{after}");
    assert_eq!(owed[0]["step"], "issue");
    assert!(owed[0].get("required_by").is_none());
    assert!(items_of(&after, "requirement_unmet").is_empty());
}

#[tokio::test]
async fn a_hold_applies_only_to_the_applicant_its_fact_names() {
    let store = Store::new();
    let operation = open_rule_case(&store, json!({
        "id": "applicant-hold", "version": 1, "slots": [{"name": "applicant", "repeats": true}],
        "steps": [{"name": "sign", "by": "applicant", "quantifier": "all_of", "outcome": true}],
        "rules": [{"step": "sign", "action": "hold", "owner": "reviewer", "citation": "pause signature",
            "when": [[{"fact": {"field": "paused", "slot": "applicant", "equals": true}}]]}]
    }), json!({"applicant": [person("a1"), person("a2")]})).await;
    let receipt = store.record(&operation, json!([
        {"kind": "fact", "key": "pause-a2", "field": "paused", "identity": person("a2"), "value": true}
    ])).await;
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(status(&frontier, "sign"), "owed");
    let blocked = items_of(&frontier, "act_blocked");
    let owed = items_of(&frontier, "act_owed");
    assert_eq!((blocked.len(), owed.len()), (1, 1), "{frontier}");
    assert_eq!(blocked[0]["identity"], person("a2"));
    assert_eq!(
        blocked[0]["held_by"],
        json!({"rule": "pause signature", "alternative": 0,
        "records": [receipt["recorded"][0]["sequence"].as_i64().unwrap()], "owner": "reviewer"})
    );
    assert_eq!(owed[0]["identity"], person("a1"));
    assert!(owed[0].get("held_by").is_none());
}

const CONSENT: &str = "representative-signs-consent";

/// A study whose representative signs consent for a participant who is a minor or cannot
/// consent. The activate rule is the type's rule 3.
fn consent_type() -> Value {
    json!({
        "id": "consent", "version": 1, "slots": [{"name": "participant", "repeats": true}],
        "steps": [{"name": "enrol", "by": "participant"},
                  {"name": CONSENT, "by": "participant", "outcome": true}],
        "rules": [
            {"step": "enrol", "action": "skip",
             "when": [[{"fact": {"field": "withdrawn", "slot": "participant", "equals": true}}]]},
            {"step": "enrol", "action": "hold", "owner": "reviewer",
             "when": [[{"fact": {"field": "paused", "present": true}}]]},
            {"step": CONSENT, "action": "skip",
             "when": [[{"fact": {"field": "declined", "slot": "participant", "equals": true}}]]},
            {"step": CONSENT, "action": "activate", "when": [
                [{"fact": {"field": "age_band", "slot": "participant", "equals": "minor"}}],
                [{"fact": {"field": "cannot_consent", "slot": "participant", "equals": true}}]
            ]}
        ]
    })
}

fn not_asked_of<'a>(frontier: &'a Value, step: &str) -> Vec<&'a Value> {
    frontier["not_asked"]["steps"]
        .as_array()
        .expect("not asked steps")
        .iter()
        .filter(|entry| entry["step"] == step)
        .collect()
}

fn participant_fact(key: &str, participant: &str, field: &str, value: Value) -> Value {
    json!({"kind": "fact", "key": key, "field": field, "identity": person(participant), "value": value})
}

/// ADR-222 A14.2: a unit not activated names, per activate rule and alternative, the fact
/// terms no fact is held for; an alternative missing none stays with `absent: []`.
#[tokio::test]
async fn a_unit_not_activated_names_the_facts_its_alternatives_lack() {
    let store = Store::new();
    let operation = open_rule_case(
        &store,
        consent_type(),
        json!({"participant": [person("p1")]}),
    )
    .await;
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(
        not_asked_of(&frontier, CONSENT),
        [
            &json!({"step": CONSENT, "reason": "not_activated", "identity": person("p1"),
            "rules": [{"rule": 3, "alternatives": [
                {"index": 0, "absent": [{"field": "age_band", "slot": "participant"}]},
                {"index": 1, "absent": [{"field": "cannot_consent", "slot": "participant"}]}
            ]}]})
        ],
        "{frontier}"
    );

    store
        .record(
            &operation,
            json!([
                participant_fact("age-p1", "p1", "age_band", json!("adult")),
                participant_fact("can-p1", "p1", "cannot_consent", json!(false))
            ]),
        )
        .await;
    let frontier = store.frontier(&operation, json!({})).await;
    let entries = not_asked_of(&frontier, CONSENT);
    assert_eq!(entries.len(), 1, "{frontier}");
    assert_eq!(
        entries[0]["rules"],
        json!([{"rule": 3, "alternatives": [
            {"index": 0, "absent": []},
            {"index": 1, "absent": []}
        ]}]),
        "{frontier}"
    );

    store
        .record(
            &operation,
            json!([participant_fact(
                "can-p1-again",
                "p1",
                "cannot_consent",
                json!(true)
            )]),
        )
        .await;
    let frontier = store.frontier(&operation, json!({})).await;
    assert!(not_asked_of(&frontier, CONSENT).is_empty(), "{frontier}");
}

/// ADR-222 A14.2: with two identities in a repeating slot and one activated, the entry is the
/// other identity's, naming what it lacks.
#[tokio::test]
async fn only_the_identity_not_activated_is_listed_with_its_own_absent_facts() {
    let store = Store::new();
    let operation = open_rule_case(
        &store,
        consent_type(),
        json!({"participant": [person("p1"), person("p2")]}),
    )
    .await;
    store
        .record(
            &operation,
            json!([
                participant_fact("can-p1", "p1", "cannot_consent", json!(true)),
                participant_fact("age-p2", "p2", "age_band", json!("adult"))
            ]),
        )
        .await;
    let frontier = store.frontier(&operation, json!({})).await;
    let entries = not_asked_of(&frontier, CONSENT);
    assert_eq!(entries.len(), 1, "{frontier}");
    assert_eq!(entries[0]["identity"], person("p2"), "{frontier}");
    assert_eq!(
        entries[0]["rules"],
        json!([{"rule": 3, "alternatives": [
            {"index": 0, "absent": []},
            {"index": 1, "absent": [{"field": "cannot_consent", "slot": "participant"}]}
        ]}]),
        "{frontier}"
    );
}

/// ADR-222 A14.2: a step with two activate rules gives two entries in the type's rule order;
/// a term about the operation names no slot, and a term that holds with its fact absent is
/// never listed.
#[tokio::test]
async fn each_activate_rule_of_the_step_is_listed_in_rule_order() {
    let store = Store::new();
    let operation = open_rule_case(
        &store,
        json!({
            "id": "escalation", "version": 1, "slots": [{"name": "clerk"}],
            "steps": [{"name": "review", "by": "clerk", "outcome": true}],
            "rules": [
                {"step": "review", "action": "activate",
                 "when": [[{"fact": {"field": "opened", "present": true}}]]},
                {"step": "review", "action": "skip",
                 "when": [[{"fact": {"field": "withdrawn", "present": true}}]]},
                {"step": "review", "action": "activate",
                 "when": [[{"fact": {"field": "escalated", "equals": true}},
                           {"fact": {"field": "closed", "present": false}}]]}
            ]
        }),
        json!({"clerk": person(PREPARER)}),
    )
    .await;
    let frontier = store.frontier(&operation, json!({})).await;
    let entries = not_asked_of(&frontier, "review");
    assert_eq!(entries.len(), 1, "{frontier}");
    assert_eq!(
        entries[0]["rules"],
        json!([
            {"rule": 0, "alternatives": [{"index": 0, "absent": [{"field": "opened"}]}]},
            {"rule": 2, "alternatives": [{"index": 0, "absent": [{"field": "escalated"}]}]}
        ]),
        "{frontier}"
    );

    store
        .record(
            &operation,
            json!([{"kind": "fact", "key": "escalated", "field": "escalated", "value": false}]),
        )
        .await;
    let frontier = store.frontier(&operation, json!({})).await;
    let entries = not_asked_of(&frontier, "review");
    assert_eq!(
        entries[0]["rules"][1],
        json!({"rule": 2, "alternatives": [{"index": 0, "absent": []}]}),
        "{frontier}"
    );
}

#[tokio::test]
async fn require_matches_the_same_applicant_the_whole_operation_or_all_other_identities() {
    let store = Store::new();
    store
        .load_fields("CLEARANCE", &[("clearance", "text")])
        .await;
    for (id, per, failing) in [
        ("applicant-clearance", Some("applicant"), vec![Some("a2")]),
        ("case-clearance", None, vec![None]),
        (
            "witness-clearance",
            Some("witness"),
            vec![Some("w2"), Some("w3")],
        ),
    ] {
        let mut term = json!({"field": "clearance", "equals": "clear"});
        let mut requirement = json!({"name": "cleared", "level": "soft", "resolved_by": "clerk"});
        if let Some(per) = per {
            term["slot"] = json!(per);
            requirement["per"] = json!(per);
        }
        requirement["holds"] = json!([{"fact": term}]);
        let operation = open_rule_case(&store, json!({
            "id": id, "version": 1, "slots": [{"name": "applicant", "repeats": true},
                {"name": "witness", "repeats": true}, {"name": "clerk"}],
            "steps": [{"name": "sign", "by": "applicant", "quantifier": "all_of", "outcome": true}],
            "requirements": [requirement],
            "rules": [{"step": "sign", "action": "require", "requirement": "cleared", "citation": "signing rule"}]
        }), json!({"applicant": [person("a1"), person("a2")], "clerk": person(PREPARER),
                   "witness": [person("w1"), person("w2"), person("w3")]})).await;
        let mut facts = vec![];
        for key in ["a1", "a2", "w1", "w2", "w3"] {
            let value = if failing.contains(&Some(key)) {
                "denied"
            } else {
                "clear"
            };
            facts.push(json!({"kind": "fact", "key": key, "field": "clearance", "identity": person(key), "value": value}));
        }
        facts.push(json!({"kind": "fact", "key": "case", "field": "clearance", "value": "denied"}));
        store.record(&operation, json!(facts)).await;
        let frontier = store.frontier(&operation, json!({})).await;
        let unmet = items_of(&frontier, "requirement_unmet");
        assert_eq!(unmet.len(), failing.len(), "{id}: {frontier}");
        for who in failing {
            assert!(
                unmet
                    .iter()
                    .any(|item| item.get("identity") == who.map(person).as_ref()),
                "{id}: {frontier}"
            );
        }
        let blocked = items_of(&frontier, "act_blocked");
        let owed = items_of(&frontier, "act_owed");
        if per == Some("applicant") {
            assert_eq!(status(&frontier, "sign"), "owed");
            assert_eq!((blocked.len(), owed.len()), (1, 1), "{id}: {frontier}");
            assert_eq!(blocked[0]["identity"], person("a2"));
            assert_eq!(owed[0]["identity"], person("a1"));
            assert!(owed[0].get("required_by").is_none());
        } else {
            assert_eq!(status(&frontier, "sign"), "blocked");
            assert_eq!((blocked.len(), owed.len()), (2, 0), "{id}: {frontier}");
            for key in ["a1", "a2"] {
                assert!(
                    blocked.iter().any(|item| item["identity"] == person(key)),
                    "{id}: {frontier}"
                );
            }
        }
        for item in blocked {
            assert_eq!(
                item["required_by"],
                json!({"rule": "signing rule", "alternative": 0, "records": [],
                "requirement": "cleared", "level": "soft", "items": unmet}),
                "{id}: {item}"
            );
        }
    }
}

#[tokio::test]
async fn inline_activation_cites_only_the_live_records_that_support_its_terms() {
    let store = Store::new();
    let document = json!({"operation_types": [{
        "id": "filing-check", "version": 1, "slots": [{"name": "clerk"}],
        "status_words": ["invalid", "valid"],
        "checks": [{"name": "validation", "results": ["invalid", "valid"]}],
        "reopens": {"invalid": ["inspect"]},
        "steps": [
            {"name": "inspect", "by": "clerk"},
            {"name": "issue", "by": "clerk", "outcome": true, "activated_by": [[
                {"step": {"name": "inspect", "done": true}},
                {"check": {"name": "validation", "result": "valid"}},
                {"observation": {"word": "valid"}},
                {"fact": {"field": "objection", "present": false}}
            ]]}
        ]
    }]});
    store
        .call(author(), "operation.define", json!({"document": document}))
        .await;
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({"type": "filing-check", "bindings": {"clerk": person(PREPARER)}}),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let result = |word: &str, at: &str| {
        json!({
            "kind": "observation", "key": word, "word": word, "producer": "registry",
            "check": "validation", "observed_at": at
        })
    };
    let receipt = store
        .record(
            operation,
            json!([
                act("first-inspection", "inspect", None),
                result("invalid", "2026-01-01T00:00:00Z"),
                result("valid", "2026-01-02T00:00:00Z"),
                act("second-inspection", "inspect", None)
            ]),
        )
        .await;
    let frontier = store
        .frontier(operation, json!({"basis": "recorded"}))
        .await;
    let owed = items_of(&frontier, "act_owed");
    assert_eq!(owed.len(), 1, "{frontier}");
    assert_eq!(owed[0]["step"], "issue");
    // The current result is also the matching observation. It precedes the live act
    // in the stream even though the step term comes first in the rule.
    assert_eq!(
        owed[0]["activated"],
        json!({
            "rule": null, "alternative": 0,
            "records": [receipt["recorded"][2]["sequence"], receipt["recorded"][3]["sequence"]]
        })
    );
}

/// For a slot that does not repeat, a step term's evidence is the unit's first live act in
/// the order records apply: the act naming the bound identity, recorded before an act naming
/// none, on either basis.
#[tokio::test]
async fn a_step_term_cites_the_units_first_act_in_apply_order() {
    let store = Store::new();
    let document = json!({"operation_types": [{
        "id": "inspection-order", "version": 1, "slots": [{"name": "clerk"}],
        "steps": [
            {"name": "inspect", "by": "clerk"},
            {"name": "issue", "by": "clerk", "outcome": true, "activated_by": [[
                {"step": {"name": "inspect", "done": true}}
            ]]}
        ]
    }]});
    store
        .call(author(), "operation.define", json!({"document": document}))
        .await;
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({"type": "inspection-order", "bindings": {"clerk": person(PREPARER)}}),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("operation id");
    let receipt = store
        .record(
            operation,
            json!([
                act("named-inspection", "inspect", Some(PREPARER)),
                act("unnamed-inspection", "inspect", None)
            ]),
        )
        .await;
    let named = receipt["recorded"][0]["sequence"]
        .as_i64()
        .expect("named act sequence");
    let unnamed = receipt["recorded"][1]["sequence"]
        .as_i64()
        .expect("unnamed act sequence");
    assert!(named < unnamed, "{receipt}");
    for basis in ["observed", "recorded"] {
        let frontier = store.frontier(operation, json!({"basis": basis})).await;
        let owed = items_of(&frontier, "act_owed");
        assert_eq!(owed.len(), 1, "{basis}: {frontier}");
        assert_eq!(owed[0]["step"], "issue");
        assert_eq!(
            owed[0]["activated"],
            json!({"rule": null, "alternative": 0, "records": [named]}),
            "{basis}: {frontier}"
        );
    }
}

/// #6892 section 4.9 row 13: a caller that reads only the namespace the types are published in
/// reads no operation opened under them. Each undeclared verb that names an operation refuses it
/// as not found, with the words an operation id that does not exist gets, and nothing is written.
#[tokio::test]
async fn a_caller_that_reads_only_the_types_reads_no_operation() {
    let store = Store::new();
    let operation = store.opened().await;
    store
        .record(&operation, json!([act("request-1", "request", None)]))
        .await;
    let before = store.frontier(&operation, json!({})).await;
    let unknown = "00000000-0000-4000-8000-000000000000";
    let calls = |id: &str| {
        [
            ("operation.frontier", json!({"operation": id})),
            ("operation.check", json!({"operation": id})),
        ]
    };
    for ((verb, params), (_, missing)) in calls(&operation).into_iter().zip(calls(unknown)) {
        let refused = store.refused(author(), verb, params).await;
        let absent = store.refused(author(), verb, missing).await;
        assert!(refused.contains("not found"), "{verb}: {refused}");
        assert_eq!(refused, absent.replace(unknown, &operation), "{verb}");
    }
    // operation.record is declared (ADR-007): named with the types' namespace, it also reads the
    // caller's default read set, which always holds local, where this operation is. It finds the
    // operation there and refuses to write it anywhere but the namespace named.
    let record = |id: &str| json!({"operation": id, "items": [act("sign-a1", "sign", Some("a1"))]});
    let refused = store
        .refused(author(), "operation.record", record(&operation))
        .await;
    assert!(
        refused.contains("operation_not_in_write_namespace"),
        "{refused}"
    );
    let absent = store
        .refused(author(), "operation.record", record(unknown))
        .await;
    assert!(absent.contains("not found"), "{absent}");
    let after = store.frontier(&operation, json!({})).await;
    assert_eq!(after["records_applied"], before["records_applied"]);
    assert_eq!(after["items"], before["items"]);
}

#[tokio::test]
async fn without_the_online_channel_the_issue_waits_on_the_submission() {
    let store = Store::new();
    let operation = store.opened().await;
    store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "channel", "field": "channel", "value": "paper"},
                act("request-1", "request", None),
                act("sign-a1", "sign", Some("a1")),
                act("sign-a2", "sign", Some("a2")),
            ]),
        )
        .await;
    let frontier = store.frontier(&operation, json!({})).await;
    let owed = items_of(&frontier, "act_owed");
    assert_eq!(owed.len(), 1, "{frontier}");
    assert_eq!(owed[0]["step"], "submit");
    let blocked = items_of(&frontier, "act_blocked");
    assert_eq!(blocked.len(), 1, "{frontier}");
    assert_eq!(blocked[0]["step"], "issue");
    assert_eq!(blocked[0]["waits_on"][0]["step"], "submit");
}

#[tokio::test]
async fn the_frontier_reads_as_of_the_observed_or_the_recorded_time() {
    let store = Store::new();
    store.defined().await;
    let opened = store
        .call(office(), "operation.open", json!({"type": "joint-filing"}))
        .await;
    let operation = opened["operation_id"].as_str().expect("id").to_owned();
    let early = "2026-01-01T08:00:00Z";
    store
        .record(
            &operation,
            json!([
                {"kind": "binding", "key": "b-a1", "slot": "applicant", "identity": person("a1"), "observed_at": early},
                {"kind": "binding", "key": "b-a2", "slot": "applicant", "identity": person("a2"), "observed_at": early},
                {"kind": "binding", "key": "b-office", "slot": "office", "identity": {"kind": "office", "key": "registry"}, "observed_at": early},
                {"kind": "binding", "key": "b-preparer", "slot": "preparer", "identity": person(PREPARER), "observed_at": early},
                {"kind": "act", "key": "request-1", "step": "request", "observed_at": "2026-01-01T09:00:00Z"},
                {"kind": "act", "key": "sign-a1", "step": "sign", "identity": person("a1"), "observed_at": "2026-01-02T09:00:00Z"},
                {"kind": "act", "key": "sign-a2", "step": "sign", "identity": person("a2"), "observed_at": "2026-01-03T09:00:00Z"},
            ]),
        )
        .await;
    let before = store
        .frontier(&operation, json!({"as_of": "2026-01-02T12:00:00Z"}))
        .await;
    assert_eq!(
        before["records_applied"], 6,
        "four bindings and two acts: {before}"
    );
    let owed = items_of(&before, "act_owed");
    assert_eq!(owed.len(), 1, "{before}");
    assert_eq!(owed[0]["identity"]["key"], "a2");

    let after = store
        .frontier(&operation, json!({"as_of": "2026-01-03T12:00:00Z"}))
        .await;
    assert_eq!(items_of(&after, "act_owed")[0]["step"], "submit");

    // Every record was stored after these observed times; on the recorded basis, an as-of time
    // before the store saw them reads none of them.
    let recorded = store
        .frontier(
            &operation,
            json!({"as_of": "2026-01-03T12:00:00Z", "basis": "recorded"}),
        )
        .await;
    assert_eq!(recorded["records_applied"], 0, "{recorded}");
    let slots: Vec<&Value> = items_of(&recorded, "slot_unbound")
        .iter()
        .map(|item| &item["slot"])
        .collect();
    assert_eq!(slots, vec!["preparer", "applicant", "office"], "{recorded}");
}

#[tokio::test]
async fn a_required_slot_nobody_bound_holds_its_steps_for_the_opener() {
    let store = Store::new();
    store.defined().await;
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({"type": "joint-filing", "bindings": {"preparer": person(PREPARER)}}),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("id").to_owned();
    let frontier = store.frontier(&operation, json!({})).await;
    let unbound = items_of(&frontier, "slot_unbound");
    let applicant = unbound
        .iter()
        .find(|item| item["slot"] == "applicant")
        .unwrap_or_else(|| panic!("applicant unbound: {frontier}"));
    assert_eq!(applicant["holds_steps"], json!(["sign"]));
    assert_eq!(applicant["supplier"], json!({"opener": PREPARER}));
    assert_eq!(items_of(&frontier, "act_owed")[0]["step"], "request");

    let bound = store
        .call(
            office(),
            "operation.bind",
            json!({"operation": operation, "slot": "applicant", "identity": person("a1")}),
        )
        .await;
    assert_eq!(bound["replayed"], false);
    let again = store
        .call(
            office(),
            "operation.bind",
            json!({"operation": operation, "slot": "applicant", "identity": person("a1")}),
        )
        .await;
    assert_eq!(again["replayed"], true, "{again}");
    assert_eq!(again["sequence"], bound["sequence"]);
    let refused = store
        .refused(
            office(),
            "operation.bind",
            json!({"operation": operation, "slot": "preparer", "identity": person("someone-else")}),
        )
        .await;
    assert!(refused.contains("slot_holds_one"), "{refused}");
}

#[tokio::test]
async fn one_caller_key_records_one_row() {
    let store = Store::new();
    let operation = store.opened().await;
    let first = store
        .record(&operation, json!([act("request-1", "request", None)]))
        .await;
    let second = store
        .record(&operation, json!([act("request-1", "request", None)]))
        .await;
    assert_eq!(first["recorded"][0]["replayed"], false);
    assert_eq!(second["recorded"][0]["replayed"], true);
    assert_eq!(
        second["recorded"][0]["sequence"],
        first["recorded"][0]["sequence"]
    );
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(
        frontier["records_applied"], 5,
        "four bindings and one act: {frontier}"
    );

    let refused = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [{"kind": "fact", "key": "request-1", "field": "channel", "value": "paper"}]}),
        )
        .await;
    assert!(refused.contains("caller_key_conflict"), "{refused}");
    let unchanged = store.frontier(&operation, json!({})).await;
    assert_eq!(unchanged["records_applied"], 5);

    let mixed = store
        .record(
            &operation,
            json!([
                act("request-1", "request", None),
                {"kind": "fact", "key": "channel", "field": "channel", "value": "paper"}
            ]),
        )
        .await;
    assert_eq!(
        mixed["recorded"],
        json!([
            {"key": "request-1", "sequence": 5, "replayed": true, "recorded_by": PREPARER},
            {"key": "channel", "sequence": 6, "replayed": false, "recorded_by": PREPARER}
        ])
    );
}

#[tokio::test]
async fn a_token_for_the_type_namespace_alone_reads_no_operation() {
    let store = Store::new();
    let operation = store.opened().await;
    let type_only = author();
    for (verb, params) in [
        ("operation.frontier", json!({"operation": operation})),
        (
            "operation.bind",
            json!({"operation": operation, "slot": "applicant", "identity": person("a3")}),
        ),
    ] {
        let refused = store.refused(type_only.clone(), verb, params).await;
        assert!(refused.contains("not found"), "{verb}: {refused}");
        assert!(
            !refused.contains("joint-filing"),
            "{verb} names nothing of the operation: {refused}"
        );
    }
    // The declared record also reads the caller's default read set, which holds local, where the
    // operation is, and refuses to write it outside the namespace named.
    let refused = store
        .refused(
            type_only,
            "operation.record",
            json!({"operation": operation, "items": [act("x", "request", None)]}),
        )
        .await;
    assert!(
        refused.contains("operation_not_in_write_namespace"),
        "{refused}"
    );
    assert!(!refused.contains("joint-filing"), "{refused}");
    // The control: the office's own token reads it, and nothing was recorded.
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(frontier["records_applied"], 4, "{frontier}");
}

/// The office again, calling with a second namespace it owns named. Declared reads include the
/// caller's default read set beside the named namespace (ADR-007).
fn office_in(namespace: &'static str) -> Caller {
    let mut caller = who(PREPARER, Some(namespace), &[TYPES]);
    caller.identity.owned_namespaces = vec![namespace.to_owned(), TYPES.to_owned()];
    caller
}

#[tokio::test]
async fn named_resolve_reads_visible_types_and_refuses_an_unreadable_type_namespace() {
    let store = Store::new();
    store.defined().await;
    store
        .call(
            author(),
            "forms.load",
            json!({"document": {
                "form_id": "scope-form", "revision": "1", "title": "Scope fixture",
                "source": {"url": "https://example.invalid/scope.pdf", "sha256": "1".repeat(64)},
                "items": []
            }}),
        )
        .await;
    let hidden_document: Value =
        serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
    store
        .call(
            who("hidden-author", Some("unreadable-types"), &[]),
            "operation.define",
            json!({"document": hidden_document}),
        )
        .await;

    // The named office retains TYPES in its default read set. Both explicit and implicit
    // type-namespace selection find the published type and resolve the visible form.
    for params in [
        json!({"type": "joint-filing", "type_namespace": TYPES, "form": "scope-form"}),
        json!({"type": "joint-filing", "form": "scope-form"}),
    ] {
        let resolved = store
            .call(office_in("office-2"), "operation.resolve", params)
            .await;
        assert_eq!(resolved["type"]["namespace"], TYPES, "{resolved}");
        assert_eq!(resolved["type"]["id"], "joint-filing", "{resolved}");
        assert_eq!(resolved["form"]["form_id"], "scope-form", "{resolved}");
    }

    // Naming a namespace outside that same caller's read set does not widen it or disclose
    // the requested type or form. The refusal includes the current cross-namespace guidance.
    let refused = store
        .refused(
            office_in("office-2"),
            "operation.resolve",
            json!({"type": "joint-filing", "type_namespace": "unreadable-types", "form": "scope-form"}),
        )
        .await;
    assert!(refused.contains("type_namespace_not_visible"), "{refused}");
    assert!(
        refused.contains("operation.open and operation.resolve read types from the caller's read set, including a named namespace."),
        "{refused}"
    );
    assert!(refused.contains("no type is looked up there"), "{refused}");
    assert!(!refused.contains("joint-filing"), "{refused}");
    assert!(!refused.contains("scope-form"), "{refused}");
    assert!(!refused.contains("not found"), "{refused}");

    // The declared open reads the type's namespace beside office-2, with type_namespace named
    // and without, and opens its operation in office-2.
    for params in [
        json!({"type": "joint-filing", "type_namespace": TYPES}),
        json!({"type": "joint-filing"}),
    ] {
        let opened = store
            .call(office_in("office-2"), "operation.open", params)
            .await;
        assert_eq!(opened["namespace"], "office-2", "{opened}");
        assert_eq!(opened["type"]["namespace"], TYPES, "{opened}");
    }
}

#[tokio::test]
async fn a_type_published_nowhere_is_not_found_naming_the_namespaces_searched() {
    let store = Store::new();
    store.defined().await;
    let refused = store
        .refused(office(), "operation.open", json!({"type": "no-such-type"}))
        .await;
    assert!(refused.contains("type_not_found"), "{refused}");
    assert!(
        refused.contains(&format!(
            "no operation type no-such-type is published in local, {TYPES}, {PREPARER};"
        )),
        "{refused}"
    );
    let refused = store
        .refused(
            office(),
            "operation.open",
            json!({"type": "joint-filing", "version": 9}),
        )
        .await;
    assert!(
        refused.contains("no operation type joint-filing version 9 is published in"),
        "{refused}"
    );
}

#[tokio::test]
async fn a_type_namespace_the_call_reads_opens_as_before() {
    let store = Store::new();
    store.defined().await;
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({"type": "joint-filing", "type_namespace": TYPES}),
        )
        .await;
    assert!(opened["operation_id"].is_string(), "{opened}");
}

#[tokio::test]
async fn a_refusal_names_nothing_held_in_a_namespace_the_call_does_not_read() {
    let store = Store::new();
    store.defined().await;
    let outsider = who("outsider", None, &[]);
    let refused = store
        .refused(
            outsider.clone(),
            "operation.open",
            json!({"type": "joint-filing"}),
        )
        .await;
    assert!(refused.contains("type_not_found"), "{refused}");
    assert!(
        refused.contains("is published in local, outsider;"),
        "{refused}"
    );
    assert!(!refused.contains(TYPES), "{refused}");

    // The namespace the caller named is echoed back; whether it holds the type is not said.
    let refused = store
        .refused(
            outsider,
            "operation.open",
            json!({"type": "joint-filing", "type_namespace": TYPES}),
        )
        .await;
    assert!(refused.contains("type_namespace_not_visible"), "{refused}");
    assert!(!refused.contains("joint-filing"), "{refused}");
    assert!(!refused.contains("is published in"), "{refused}");
}

#[tokio::test]
async fn the_namespace_holding_the_type_opens_and_records_nothing() {
    let store = Store::new();
    let operation = store.opened().await;
    let refused = store
        .refused(author(), "operation.open", json!({"type": "joint-filing"}))
        .await;
    assert!(refused.contains("instance_in_type_namespace"), "{refused}");

    let refused = store
        .refused(
            author(),
            "operation.record",
            json!({"operation": operation, "items": [act("x", "request", None)]}),
        )
        .await;
    assert!(
        refused.contains("operation_not_in_write_namespace"),
        "{refused}"
    );
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(
        frontier["records_applied"], 4,
        "nothing was recorded: {frontier}"
    );
}

#[tokio::test]
async fn publishing_is_immutable_per_version() {
    let store = Store::new();
    let first = store.defined().await;
    assert_eq!(first["published"].as_array().expect("published").len(), 1);
    assert_eq!(
        first["published"][0]["steps"]
            .as_array()
            .expect("steps")
            .len(),
        4
    );
    let again = store.defined().await;
    assert_eq!(again["published"], json!([]));
    assert_eq!(
        again["already_published"][0]["digest"],
        first["published"][0]["digest"]
    );

    let mut changed: Value =
        serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
    changed["operation_types"][0]["steps"][1]["quantifier"] = json!("at_least_one");
    let refused = store
        .refused(author(), "operation.define", json!({"document": changed}))
        .await;
    assert!(refused.contains("version_conflict"), "{refused}");

    changed["operation_types"][0]["version"] = json!(2);
    let second = store
        .call(author(), "operation.define", json!({"document": changed}))
        .await;
    assert_eq!(second["published"][0]["version"], 2);
}

#[tokio::test]
async fn an_act_waits_for_its_required_slot_to_be_bound() {
    let store = Store::new();
    store.defined().await;
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({"type": "joint-filing", "bindings": {"preparer": person(PREPARER)}}),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("id").to_owned();
    let refused = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [act("sign-a1", "sign", Some("a1"))]}),
        )
        .await;
    assert!(refused.contains("act_slot_unbound"), "{refused}");
    assert!(refused.contains("applicant"), "{refused}");
    let refused = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [act("issue-r", "issue", None)]}),
        )
        .await;
    assert!(refused.contains("act_slot_unbound"), "{refused}");
    let frontier = store.frontier(&operation, json!({})).await;
    assert_ne!(status(&frontier, "sign"), "done", "{frontier}");
    assert_ne!(status(&frontier, "issue"), "done", "{frontier}");

    // A binding earlier in the same call counts, and the act after it lands.
    let recorded = store
        .record(
            &operation,
            json!([
                {"kind": "binding", "key": "b-a1", "slot": "applicant", "identity": person("a1")},
                act("sign-a1", "sign", Some("a1")),
            ]),
        )
        .await;
    assert_eq!(
        recorded["recorded"].as_array().expect("recorded").len(),
        2,
        "{recorded}"
    );
    assert_eq!(recorded["recorded"][1]["replayed"], false, "{recorded}");
    // The slot the act is asked of is the one that must be bound: preparer is, so request lands.
    store
        .record(
            &operation,
            json!([act("request-p", "request", Some(PREPARER))]),
        )
        .await;
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(status(&frontier, "request"), "done", "{frontier}");
}

#[tokio::test]
async fn acts_name_an_identity_bound_to_their_slot() {
    let store = Store::new();
    let operation = store.opened().await;
    let refused = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [act("sign-x", "sign", None)]}),
        )
        .await;
    assert!(refused.contains("act_identity_required"), "{refused}");
    let refused = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [act("sign-x", "sign", Some("stranger"))]}),
        )
        .await;
    assert!(refused.contains("act_identity_unbound"), "{refused}");
    // The preparer slot holds one identity: an act naming anyone else is refused, and it
    // would otherwise have turned the step done.
    let refused = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [act("request-x", "request", Some("stranger"))]}),
        )
        .await;
    assert!(refused.contains("act_identity_unbound"), "{refused}");
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(status(&frontier, "request"), "owed");
    store
        .record(
            &operation,
            json!([act("request-p", "request", Some(PREPARER))]),
        )
        .await;
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(status(&frontier, "request"), "done");
    let refused = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [act("x", "approve", None)]}),
        )
        .await;
    assert!(refused.contains("unknown_step"), "{refused}");
}

fn chain(id: &str, steps: usize) -> Value {
    let steps: Vec<Value> = (0..steps)
        .map(|i| {
            let mut step = json!({"name": format!("s{i}"), "by": "office"});
            if i > 0 {
                step["after"] = json!([format!("s{}", i - 1)]);
            }
            if i + 1 == steps {
                step["outcome"] = json!(true);
            }
            step
        })
        .collect();
    json!({"operation_types": [{"id": id, "version": 1, "slots": [{"name": "office"}], "steps": steps}]})
}

#[tokio::test]
async fn a_type_declares_at_most_256_steps() {
    let store = Store::new();
    let published = store
        .call(
            author(),
            "operation.define",
            json!({"document": chain("long", 256)}),
        )
        .await;
    assert_eq!(published["published"][0]["version"], 1, "{published}");
    let refused = store
        .refused(
            author(),
            "operation.define",
            json!({"document": chain("longer", 257)}),
        )
        .await;
    assert!(refused.contains("too_many_steps"), "{refused}");
}

#[tokio::test]
async fn at_least_one_is_done_when_one_identity_acts() {
    let store = Store::new();
    let mut document: Value =
        serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
    document["operation_types"][0]["id"] = json!("single-signature-filing");
    document["operation_types"][0]["steps"][1]["quantifier"] = json!("at_least_one");
    store
        .call(author(), "operation.define", json!({"document": document}))
        .await;
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({
                "type": "single-signature-filing",
                "bindings": {"applicant": [person("a1"), person("a2")], "office": {"kind": "office", "key": "registry"}, "preparer": person(PREPARER)}
            }),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("id").to_owned();
    let before = {
        store
            .record(&operation, json!([act("request-1", "request", None)]))
            .await;
        store.frontier(&operation, json!({})).await
    };
    assert_eq!(
        items_of(&before, "act_owed").len(),
        2,
        "either applicant may sign: {before}"
    );
    store
        .record(&operation, json!([act("sign-a2", "sign", Some("a2"))]))
        .await;
    let after = store.frontier(&operation, json!({})).await;
    assert_eq!(status(&after, "sign"), "done");
    assert_eq!(items_of(&after, "act_owed")[0]["step"], "submit");
}

impl Store {
    /// Loads, in the type namespace, one form whose clerk fills one line per field given.
    async fn load_fields(&self, form_id: &str, fields: &[(&str, &str)]) {
        let items: Vec<Value> = fields
            .iter()
            .enumerate()
            .map(|(i, (name, _))| {
                json!({"label": name, "page": 1, "order": i + 1, "item_kind": "text",
                    "filled_by": "clerk", "about": "clerk", "field": name})
            })
            .collect();
        let definitions: Vec<Value> = fields
            .iter()
            .map(|(name, value_type)| {
                json!({"name": name, "definition": format!("The {name} of a filing."), "value_type": value_type})
            })
            .collect();
        let loaded = self
            .call(
                author(),
                "forms.load",
                json!({"document": {
                    "form_id": form_id,
                    "revision": "2026-01",
                    "title": format!("Form {form_id}"),
                    "source": {"url": format!("https://forms.example/{form_id}.pdf"), "sha256": "7".repeat(64)},
                    "terms": {"kinds": ["person"], "roles": ["clerk"]},
                    "subjects": [{"id": "clerk", "kind": "person", "role": "clerk"}],
                    "fields": definitions,
                    "items": items,
                }}),
            )
            .await;
        assert_eq!(loaded["loaded"], true, "{loaded}");
    }
}

#[tokio::test]
async fn a_step_waits_on_the_step_that_produces_what_it_requires() {
    let store = Store::new();
    let field = "case number";
    store.load_fields("CASE-1", &[(field, "identifier")]).await;
    // `issue` requires what `assign` produces and names no `after`; the second type names the
    // field in another case and spacing on each side.
    for (id, produced, required) in [
        ("numbered-case", field, field),
        ("mixed-case", "Case  Number", "CASE number"),
    ] {
        let document = json!({"operation_types": [{
            "id": id,
            "version": 1,
            "slots": [{"name": "clerk"}],
            "steps": [
                {"name": "assign", "by": "clerk", "produces": [{"field": produced, "class": "stated"}]},
                {"name": "issue", "by": "clerk", "requires": [{"field": required, "value_type": "identifier"}], "outcome": true}
            ]
        }]});
        store
            .call(author(), "operation.define", json!({"document": document}))
            .await;
        let opened = store
            .call(
                office(),
                "operation.open",
                json!({"type": id, "bindings": {"clerk": person("c1")}}),
            )
            .await;
        let operation = opened["operation_id"].as_str().expect("id").to_owned();

        let before = store.frontier(&operation, json!({})).await;
        let owed = items_of(&before, "act_owed");
        assert_eq!(owed.len(), 1, "{id}: {before}");
        assert_eq!(owed[0]["step"], "assign");
        let blocked = items_of(&before, "act_blocked");
        assert_eq!(blocked.len(), 1, "{id}: {before}");
        assert_eq!(blocked[0]["step"], "issue");
        assert_eq!(
            blocked[0]["waits_on"][0]["step"], "assign",
            "{id}: {before}"
        );
        assert_eq!(status(&before, "issue"), "blocked");

        // Done, `assign` left no case number: `issue` is not owed while its input is missing.
        store
            .record(
                &operation,
                json!([act(&format!("assign-{id}"), "assign", None)]),
            )
            .await;
        let after = store.frontier(&operation, json!({})).await;
        assert!(items_of(&after, "act_owed").is_empty(), "{id}: {after}");
        assert!(items_of(&after, "act_blocked").is_empty(), "{id}: {after}");
        let missing = items_of(&after, "input_missing");
        assert_eq!(missing.len(), 1, "{id}: {after}");
        assert_eq!(missing[0]["step"], "issue");
        // The canonical name, whatever case the type was written in.
        assert_eq!(missing[0]["field"], field, "{id}: {after}");
        assert_eq!(missing[0]["value_type"], "identifier");
        assert_eq!(missing[0]["produced_by"], json!(["assign"]));
        assert_eq!(
            missing[0]["supplier"],
            json!({"slot": "clerk", "identity": person("c1")})
        );
        assert!(missing[0].get("slot").is_none(), "about the operation");
        // The case form asks for the number and states it nowhere, so it is no place.
        assert_eq!(missing[0]["places"], json!([]), "{id}: {after}");
        assert_eq!(missing[0]["stated_in_part"], json!([]));
        assert_eq!(after["source_order"], Value::Null, "{after}");
        assert_eq!(after["form_revisions"], json!([]), "{after}");

        store
            .record(
                &operation,
                json!([{"kind": "fact", "key": "case-number", "field": field, "value": "C-1"}]),
            )
            .await;
        let recorded = store.frontier(&operation, json!({})).await;
        let owed = items_of(&recorded, "act_owed");
        assert_eq!(owed.len(), 1, "{id}: {recorded}");
        assert_eq!(owed[0]["step"], "issue");
        assert!(
            items_of(&recorded, "input_missing").is_empty(),
            "{id}: {recorded}"
        );
    }
}

#[tokio::test]
async fn the_issue_waits_on_a_value_the_signature_produces() {
    let store = Store::new();
    let field = "signed date";
    store.load_fields("SIGNED-1", &[(field, "date")]).await;
    let mut document: Value =
        serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
    document["operation_types"][0]["id"] = json!("dated-filing");
    document["operation_types"][0]["steps"][1]["produces"] =
        json!([{"field": field, "class": "stated"}]);
    document["operation_types"][0]["steps"][3]["requires"] =
        json!([{"field": field, "value_type": "date"}]);
    let defined = store
        .call(author(), "operation.define", json!({"document": document}))
        .await;
    let issue = &defined["published"][0];
    assert_eq!(issue["id"], "dated-filing", "{defined}");
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({
                "type": "dated-filing",
                "bindings": {"applicant": [person("a1"), person("a2")], "office": {"kind": "office", "key": "registry"}, "preparer": person(PREPARER)}
            }),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("id").to_owned();
    store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "channel", "field": "channel", "value": "online"},
                act("request-1", "request", None),
                act("sign-a1", "sign", Some("a1")),
            ]),
        )
        .await;
    // One signature owed: `issue` waits on `sign`, through the bypassed submission too.
    let partly = store.frontier(&operation, json!({})).await;
    assert!(items_of(&partly, "input_missing").is_empty(), "{partly}");
    let blocked = items_of(&partly, "act_blocked");
    assert_eq!(blocked.len(), 1, "{partly}");
    assert_eq!(blocked[0]["step"], "issue");
    assert_eq!(blocked[0]["waits_on"][0]["step"], "sign", "{partly}");

    store
        .record(&operation, json!([act("sign-a2", "sign", Some("a2"))]))
        .await;
    let signed = store.frontier(&operation, json!({})).await;
    assert!(items_of(&signed, "act_owed").is_empty(), "{signed}");
    let missing = items_of(&signed, "input_missing");
    assert_eq!(missing.len(), 1, "{signed}");
    assert_eq!(missing[0]["step"], "issue");
    assert_eq!(missing[0]["produced_by"], json!(["sign"]));
    assert_eq!(missing[0]["by"], "office");
    assert_eq!(missing[0]["places"], json!([]), "{signed}");
    // It groups with the office's other items.
    let group = signed["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .find(|group| group["supplier"]["slot"] == "office")
        .unwrap_or_else(|| panic!("an office group: {signed}"));
    assert_eq!(group["items"][0]["kind"], "input_missing");

    store
        .record(
            &operation,
            json!([{"kind": "fact", "key": "signed", "field": field, "value": "2026-11-27"}]),
        )
        .await;
    let dated = store.frontier(&operation, json!({})).await;
    assert_eq!(items_of(&dated, "act_owed")[0]["step"], "issue", "{dated}");
}

#[tokio::test]
async fn a_value_required_of_a_repeating_slot_is_sought_of_each_identity_bound_to_it() {
    let store = Store::new();
    let field = "tax number";
    store.load_fields("TAX-1", &[(field, "identifier")]).await;
    let mut document: Value =
        serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
    document["operation_types"][0]["id"] = json!("taxed-filing");
    // The office issues once, and needs the tax number of every applicant.
    document["operation_types"][0]["steps"][3]["requires"] =
        json!([{"field": field, "value_type": "identifier", "slot": "applicant"}]);
    let defined = store
        .call(author(), "operation.define", json!({"document": document}))
        .await;
    assert_eq!(defined["published"][0]["id"], "taxed-filing", "{defined}");
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({
                "type": "taxed-filing",
                "bindings": {"applicant": [person("a1"), person("a2")], "office": {"kind": "office", "key": "registry"}, "preparer": person(PREPARER)}
            }),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("id").to_owned();
    store
        .record(
            &operation,
            json!([
                {"kind": "fact", "key": "channel", "field": "channel", "value": "online"},
                act("request-1", "request", None),
                act("sign-a1", "sign", Some("a1")),
                act("sign-a2", "sign", Some("a2")),
            ]),
        )
        .await;
    let identities = |frontier: &Value| -> Vec<Value> {
        items_of(frontier, "input_missing")
            .iter()
            .map(|item| item["identity"].clone())
            .collect()
    };
    let none = store.frontier(&operation, json!({})).await;
    assert!(items_of(&none, "act_owed").is_empty(), "{none}");
    assert_eq!(
        identities(&none),
        vec![person("a1"), person("a2")],
        "{none}"
    );

    store
        .record(
            &operation,
            json!([{"kind": "fact", "key": "tax-a1", "field": field, "value": "T-1", "identity": person("a1")}]),
        )
        .await;
    let one = store.frontier(&operation, json!({})).await;
    assert!(items_of(&one, "act_owed").is_empty(), "{one}");
    assert_eq!(identities(&one), vec![person("a2")], "{one}");
    let missing = items_of(&one, "input_missing");
    assert_eq!(missing[0]["step"], "issue");
    assert_eq!(missing[0]["slot"], "applicant");
    assert_eq!(missing[0]["by"], "office");

    store
        .record(
            &operation,
            json!([{"kind": "fact", "key": "tax-a2", "field": field, "value": "T-2", "identity": person("a2")}]),
        )
        .await;
    let both = store.frontier(&operation, json!({})).await;
    assert_eq!(items_of(&both, "act_owed")[0]["step"], "issue", "{both}");
    assert!(items_of(&both, "input_missing").is_empty(), "{both}");
}

const PERMIT: &str = "permit number";
const REFERENCE: &str = "permit reference";

/// A record of `document_type` whose lines state each (field, subject) given. Its subjects are
/// a holder and a witness.
fn stating_record(form_id: &str, n: u8, document_type: Value, lines: &[(&str, &str)]) -> Value {
    let items: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(i, (field, subject))| {
            json!({"label": format!("{field} of the {subject}"), "page": 1, "order": i + 1,
                "item_kind": "text", "relation": "states", "about": subject, "field": field})
        })
        .collect();
    json!({
        "form_id": form_id,
        "revision": "2026-01",
        "title": format!("Record {form_id}"),
        "source": {"url": format!("https://forms.example/{form_id}.pdf"), "sha256": n.to_string().repeat(64)},
        "document_type": document_type,
        "terms": {"kinds": ["person"], "roles": ["holder", "witness"]},
        "subjects": [
            {"id": "holder", "kind": "person", "role": "holder"},
            {"id": "witness", "kind": "person", "role": "witness"}
        ],
        "fields": [
            {"name": REFERENCE, "definition": "Any reference a registry gives a permit.", "value_type": "identifier"},
            {"name": PERMIT, "definition": "The number a registry gives a permit.", "value_type": "identifier",
                "narrows": REFERENCE}
        ],
        "items": items,
    })
}

#[tokio::test]
async fn a_missing_input_lists_its_places_in_the_source_order_and_its_parent_stated_in_part() {
    let forms_dispatches = Arc::new(FormsDispatchCounter::default());
    let store = Store::with_gate(forms_dispatches.clone());
    let system = |id: &str, name: &str| json!({"id": id, "name": name, "system": true});
    for (form_id, n, document_type, lines) in [
        (
            "ARCH-1",
            1,
            system("archive-index", "Archive index"),
            vec![(PERMIT, "holder")],
        ),
        (
            "REG-1",
            2,
            json!({"id": "registry-extract", "name": "Registry extract", "origin": "third_party"}),
            vec![(PERMIT, "witness"), (PERMIT, "holder")],
        ),
        (
            "ZETA-1",
            3,
            system("zeta-portal", "Zeta portal"),
            vec![(PERMIT, "holder")],
        ),
        // States the number only of the witness, who fills no slot of the type.
        (
            "WIT-1",
            4,
            system("witness-log", "Witness log"),
            vec![(PERMIT, "witness")],
        ),
        (
            "LEDGER-1",
            5,
            system("ledger-portal", "Ledger portal"),
            vec![(REFERENCE, "holder"), (REFERENCE, "witness")],
        ),
    ] {
        let loaded = store
            .call(
                author(),
                "forms.load",
                json!({"document": stating_record(form_id, n, document_type, &lines)}),
            )
            .await;
        assert_eq!(loaded["loaded"], true, "{loaded}");
    }
    // Each record loads the permit number as narrowing the permit reference; no edge is
    // written by hand.
    let child = store
        .call(author(), "forms.neighbourhood", json!({"node": PERMIT}))
        .await;
    assert_eq!(child["broader"], json!([REFERENCE]), "{child}");
    assert_eq!(child["general"], json!([]), "{child}");

    let document = json!({
        "source_order": {"version": 1, "places": ["zeta-portal", "registry-extract"]},
        "operation_types": [{
            "id": "permit-renewal",
            "version": 1,
            "slots": [{"name": "holder", "kind": "person", "role": "holder"}],
            "steps": [{"name": "renew", "by": "holder", "outcome": true,
                "requires": [{"field": PERMIT, "value_type": "identifier", "slot": "holder"}]}]
        }]
    });
    let defined = store
        .call(author(), "operation.define", json!({"document": document}))
        .await;
    assert_eq!(defined["source_order_published"]["version"], 1, "{defined}");
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({"type": "permit-renewal", "bindings": {"holder": person("h1")}}),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("id").to_owned();

    let line = |form: &str| json!({"form": form, "revision": "2026-01", "subject": "holder"});
    let place = |document_type: &str, system: bool, form: &str| json!({"document_type": document_type, "system": system, "lines": [line(form)]});
    let before_missing = forms_dispatches.calls.load(Ordering::Relaxed);
    let view = store.frontier(&operation, json!({})).await;
    assert!(
        forms_dispatches.calls.load(Ordering::Relaxed) > before_missing,
        "missing input must read forms"
    );
    assert!(items_of(&view, "act_owed").is_empty(), "{view}");
    let missing = items_of(&view, "input_missing");
    assert_eq!(missing.len(), 1, "{view}");
    assert_eq!(missing[0]["slot"], "holder");
    assert_eq!(missing[0]["identity"], person("h1"));
    // The source order's places in its order, then the rest by name; only the holder's lines.
    assert_eq!(
        missing[0]["places"],
        json!([
            place("zeta-portal", true, "ZETA-1"),
            place("registry-extract", false, "REG-1"),
            place("archive-index", true, "ARCH-1"),
        ]),
        "{view}"
    );
    assert_eq!(
        missing[0]["stated_in_part"],
        json!([{"form": "LEDGER-1", "revision": "2026-01", "subject": "holder",
            "stated": REFERENCE, "required": PERMIT, "document_type": "ledger-portal", "system": true}]),
        "{view}"
    );
    assert_eq!(
        view["source_order"],
        json!({"namespace": TYPES, "version": 1, "digest": defined["source_order_published"]["digest"]}),
        "{view}"
    );
    let read: Vec<Value> = ["ARCH-1", "LEDGER-1", "REG-1", "WIT-1", "ZETA-1"]
        .into_iter()
        .map(|form| json!({"form": form, "revision": "2026-01"}))
        .collect();
    assert_eq!(view["form_revisions"], json!(read), "{view}");

    // The newest source order governs, and the places it leaves out follow by name.
    let reordered = store
        .call(
            author(),
            "operation.define",
            json!({"document": {"source_order": {"version": 2, "places": ["registry-extract"]}}}),
        )
        .await;
    assert_eq!(
        reordered["source_order_published"]["version"], 2,
        "{reordered}"
    );
    let view = store.frontier(&operation, json!({})).await;
    assert_eq!(
        items_of(&view, "input_missing")[0]["places"],
        json!([
            place("registry-extract", false, "REG-1"),
            place("archive-index", true, "ARCH-1"),
            place("zeta-portal", true, "ZETA-1"),
        ]),
        "{view}"
    );
    assert_eq!(view["source_order"]["version"], 2, "{view}");

    // Once the holder's number is recorded no input is missing, so neither the source order
    // nor any form is read.
    store
        .record(
            &operation,
            json!([{"kind": "fact", "key": "permit-h1", "field": PERMIT, "value": "P-1", "identity": person("h1")}]),
        )
        .await;
    let before_supplied = forms_dispatches.calls.load(Ordering::Relaxed);
    let held = store.frontier(&operation, json!({})).await;
    assert_eq!(
        forms_dispatches.calls.load(Ordering::Relaxed),
        before_supplied,
        "supplied input must skip forms"
    );
    assert!(items_of(&held, "input_missing").is_empty(), "{held}");
    assert_eq!(items_of(&held, "act_owed").len(), 1, "{held}");
    assert_eq!(held["source_order"], Value::Null, "{held}");
    assert_eq!(held["form_revisions"], json!([]), "{held}");
}

#[tokio::test]
async fn stated_in_part_walks_the_whole_chain_nearest_first_and_skips_a_general_wording() {
    let store = Store::new();
    let line = |order: u32, field: &str, subject: &str| {
        json!({"label": format!("{field} of the {subject}"), "page": 1, "order": order,
            "item_kind": "text", "relation": "states", "about": subject, "field": field})
    };
    let code = json!({"name": "code", "definition": "The code a registry gives a permit.", "value_type": "identifier"});
    let mut narrowing = code.clone();
    narrowing["narrows"] = json!(PERMIT);
    // The reference's line is printed before the permit number's.
    let record = json!({
        "form_id": "CHAIN-1",
        "revision": "2026-01",
        "title": "Record CHAIN-1",
        "source": {"url": "https://forms.example/CHAIN-1.pdf", "sha256": "7".repeat(64)},
        "document_type": {"id": "chain-portal", "name": "Chain portal", "system": true},
        "terms": {"kinds": ["person"], "roles": ["holder", "witness"]},
        "subjects": [
            {"id": "holder", "kind": "person", "role": "holder"},
            {"id": "witness", "kind": "person", "role": "witness"}
        ],
        "fields": [
            {"name": REFERENCE, "definition": "Any reference a registry gives a permit.", "value_type": "identifier"},
            {"name": PERMIT, "definition": "The number a registry gives a permit.", "value_type": "identifier",
                "narrows": REFERENCE},
            narrowing
        ],
        "items": [line(1, REFERENCE, "holder"), line(2, PERMIT, "holder"), line(3, "code", "witness")],
    });
    let loaded = store
        .call(author(), "forms.load", json!({"document": record}))
        .await;
    assert_eq!(loaded["loaded"], true, "{loaded}");

    // The wording "code" is split: the field the step requires keeps its narrows and is
    // held by a general wording beside a parcel code the holder's line states.
    let mut holder_code = line(4, "code", "holder");
    holder_code.as_object_mut().expect("line").remove("field");
    let added = store
        .call(
            author(),
            "forms.add_item",
            json!({"form": "CHAIN-1", "item": holder_code, "field": code}),
        )
        .await;
    store
        .call(
            author(),
            "forms.split",
            json!({
                "field": "code",
                "item": added["item"]["id"],
                "existing_name": "permit code",
                "new_name": "parcel code",
                "new_definition": "The code a registry gives a parcel."
            }),
        )
        .await;
    let required = store
        .call(
            author(),
            "forms.neighbourhood",
            json!({"node": "permit code"}),
        )
        .await;
    assert_eq!(required["broader"], json!([PERMIT]), "{required}");
    assert_eq!(required["general"], json!(["code"]), "{required}");

    let document = json!({
        "operation_types": [{
            "id": "permit-check",
            "version": 1,
            "slots": [{"name": "holder", "kind": "person", "role": "holder"}],
            "steps": [{"name": "check", "by": "holder", "outcome": true,
                "requires": [{"field": "permit code", "value_type": "identifier", "slot": "holder"}]}]
        }]
    });
    store
        .call(author(), "operation.define", json!({"document": document}))
        .await;
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({"type": "permit-check", "bindings": {"holder": person("h1")}}),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("id").to_owned();

    let view = store.frontier(&operation, json!({})).await;
    let missing = items_of(&view, "input_missing");
    assert_eq!(missing.len(), 1, "{view}");
    assert_eq!(missing[0]["places"], json!([]), "{view}");
    let part = |stated: &str| {
        json!({"form": "CHAIN-1", "revision": "2026-01", "subject": "holder", "stated": stated,
            "required": "permit code", "document_type": "chain-portal", "system": true})
    };
    assert_eq!(
        missing[0]["stated_in_part"],
        json!([part(PERMIT), part(REFERENCE)]),
        "{view}"
    );
}

fn fact(key: &str, value: Value) -> Value {
    json!({"kind": "fact", "key": key, "field": "note", "value": value})
}

#[tokio::test]
async fn a_call_above_the_item_limit_is_refused_and_records_nothing() {
    let store = Store::new();
    let operation = store.opened().await;
    let over: Vec<Value> = (0..1001)
        .map(|i| fact(&format!("note-{i}"), json!(i)))
        .collect();
    let refused = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": over}),
        )
        .await;
    assert!(refused.contains("too_many_items"), "{refused}");
    assert!(
        refused.contains("1001") && refused.contains("1000"),
        "{refused}"
    );
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(
        frontier["records_applied"], 4,
        "nothing was recorded: {frontier}"
    );

    // The control: a call of exactly the limit is recorded whole.
    let at_limit: Vec<Value> = (0..1000)
        .map(|i| fact(&format!("note-{i}"), json!(i)))
        .collect();
    let recorded = store.record(&operation, json!(at_limit)).await;
    assert_eq!(
        recorded["recorded"].as_array().expect("recorded").len(),
        1000
    );
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(frontier["records_applied"], 1004, "{frontier}");
}

#[tokio::test]
async fn a_fact_value_above_the_size_limit_is_refused_and_its_call_records_nothing() {
    let store = Store::new();
    let operation = store.opened().await;
    // A string of n characters is n + 2 bytes as JSON.
    let at_limit = "x".repeat(8192 - 2);
    let over = "x".repeat(8192 - 1);
    let refused = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [fact("small", json!("paper")), fact("large", json!(over))]}),
        )
        .await;
    assert!(refused.contains("fact_value_too_large"), "{refused}");
    assert!(
        refused.contains("items[1]") && refused.contains("8193"),
        "{refused}"
    );
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(
        frontier["records_applied"], 4,
        "the small fact beside it was not recorded either: {frontier}"
    );

    // The control: a value of exactly the limit is recorded.
    let recorded = store
        .record(&operation, json!([fact("large", json!(at_limit))]))
        .await;
    assert_eq!(recorded["recorded"][0]["replayed"], false, "{recorded}");
    let frontier = store.frontier(&operation, json!({})).await;
    assert_eq!(frontier["records_applied"], 5, "{frontier}");
}

#[tokio::test]
async fn a_definition_refuses_a_colon_in_a_slot_identity_kind() {
    let store = Store::new();
    let error = store
        .refused(
            author(),
            "operation.define",
            json!({"document": {"operation_types": [{
                "id": "colon-kind", "version": 1,
                "slots": [{"name": "applicant", "kind": "person:dept", "role": "applicant"}],
                "steps": [{"name": "sign", "by": "applicant", "outcome": true}]
            }]}}),
        )
        .await;
    assert!(error.contains("slot applicant"), "{error}");
    assert!(
        error.contains("identity kind must not contain ':'"),
        "{error}"
    );
}

#[tokio::test]
async fn identity_kinds_with_a_colon_are_refused_without_writes() {
    let store = Store::new();
    store.defined().await;
    let invalid = json!({"kind": "person:dept", "key": "boss"});
    let before_open = store
        .call(office(), "operation.export_records", json!({}))
        .await;
    let error = store
        .refused(
            office(),
            "operation.open",
            json!({"type": "joint-filing", "bindings": {"applicant": invalid}}),
        )
        .await;
    // Without the identity-kind guard, this open is accepted, so this test fails.
    assert!(
        error.contains("identity kind must not contain ':'"),
        "{error}"
    );
    assert_eq!(
        store
            .call(office(), "operation.export_records", json!({}))
            .await,
        before_open
    );

    let opened = store
        .call(office(), "operation.open", json!({"type": "joint-filing"}))
        .await;
    let operation = opened["operation_id"].as_str().expect("id");
    let before = store
        .call(office(), "operation.export_records", json!({}))
        .await;
    let error = store
        .refused(
            office(),
            "operation.bind",
            json!({"operation": operation, "slot": "applicant", "identity": invalid}),
        )
        .await;
    assert!(
        error.contains("identity kind must not contain ':'"),
        "{error}"
    );
    assert_eq!(
        store
            .call(office(), "operation.export_records", json!({}))
            .await,
        before
    );

    let error = store
        .refused(
            office(),
            "operation.record",
            json!({"operation": operation, "items": [
                {"kind": "fact", "key": "valid-first", "field": "channel", "value": "online"},
                {"kind": "fact", "key": "invalid-second", "field": "channel", "value": "paper", "identity": invalid}
            ]}),
        )
        .await;
    assert!(
        error.contains("identity kind must not contain ':'"),
        "{error}"
    );
    assert_eq!(
        store
            .call(office(), "operation.export_records", json!({}))
            .await,
        before
    );
}

#[tokio::test]
async fn colon_in_identity_key_keeps_bindings_and_facts_distinct() {
    let store = Store::new();
    let field = "tax number";
    store
        .load_fields("COLON-KEY", &[(field, "identifier")])
        .await;
    let mut document: Value =
        serde_json::from_str(include_str!("fixtures/joint-filing.json")).expect("fixture");
    document["operation_types"][0]["id"] = json!("colon-key-filing");
    document["operation_types"][0]["steps"][3]["requires"] =
        json!([{"field": field, "value_type": "identifier", "slot": "applicant"}]);
    store
        .call(author(), "operation.define", json!({"document": document}))
        .await;
    let opened = store
        .call(
            office(),
            "operation.open",
            json!({"type": "colon-key-filing", "bindings": {
                "applicant": [person("dept:boss"), person("dept")],
                "office": {"kind": "office", "key": "registry"},
                "preparer": person(PREPARER)
            }}),
        )
        .await;
    let operation = opened["operation_id"].as_str().expect("id");
    store
        .record(
            operation,
            json!([
                {"kind": "fact", "key": "channel", "field": "channel", "value": "online"},
                act("request", "request", None),
                act("sign-colon", "sign", Some("dept:boss")),
                act("sign-plain", "sign", Some("dept"))
            ]),
        )
        .await;
    let missing_identities = |frontier: &Value| -> Vec<Value> {
        items_of(frontier, "input_missing")
            .iter()
            .map(|item| item["identity"].clone())
            .collect()
    };
    let none = store.frontier(operation, json!({})).await;
    let mut missing = missing_identities(&none);
    missing.sort_by_key(Value::to_string);
    let mut expected = vec![person("dept:boss"), person("dept")];
    expected.sort_by_key(Value::to_string);
    assert_eq!(missing, expected, "{none}");

    store
        .record(
            operation,
            json!([{"kind": "fact", "key": "colon-tax", "field": field,
        "value": "T-1", "identity": person("dept:boss")}]),
        )
        .await;
    let one = store.frontier(operation, json!({})).await;
    assert_eq!(missing_identities(&one), vec![person("dept")], "{one}");
    store
        .record(
            operation,
            json!([{"kind": "fact", "key": "plain-tax", "field": field,
        "value": "T-2", "identity": person("dept")}]),
        )
        .await;
    let both = store.frontier(operation, json!({})).await;
    assert!(missing_identities(&both).is_empty(), "{both}");
    assert_eq!(items_of(&both, "act_owed")[0]["step"], "issue", "{both}");
}
