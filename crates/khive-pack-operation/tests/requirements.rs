//! Requirements, observations and reopenings (ADR-222 Amendment 3), run against an in-memory
//! store.
//!
//! The fixture is a permit review: each applicant's identity is checked, a clerk searches the
//! lien register, the clerk reviews, and the clerk issues. A rejection reopens the review and the
//! signatures. Every record past the bindings carries an observed time in 2030, so each frontier
//! names its `as_of`.

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, PackRegistry, RequestIdentity, RuntimeConfig, VerbRegistry, VerbRegistryBuilder,
};
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

const TYPES: &str = "review-types";
const CLERK: &str = "clerk-1";
const LIEN: &str = "lien status";
const CASE: &str = "case number";

const D1: &str = "2030-01-01T09:00:00Z";
const D2: &str = "2030-01-02T09:00:00Z";
const D3: &str = "2030-01-03T09:00:00Z";
const D4: &str = "2030-01-04T09:00:00Z";

struct Store {
    registry: VerbRegistry,
    _runtime: KhiveRuntime,
}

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

fn author() -> Caller {
    who("type-author", Some(TYPES), &[])
}

fn office() -> Caller {
    who(CLERK, None, &[TYPES])
}

fn with_namespace(caller: &Caller, mut params: Value) -> Value {
    if let (Some(namespace), Value::Object(map)) = (caller.explicit, &mut params) {
        map.insert("namespace".to_owned(), json!(namespace));
    }
    params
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
            actor_id: Some(CLERK.to_owned()),
            ..RuntimeConfig::no_embeddings()
        })
        .expect("in-memory runtime without embedding services");
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some(CLERK.to_owned()));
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

    /// Loads the two fields the requirements read, in the type namespace.
    async fn load_fields(&self) {
        let fields = [(LIEN, "text"), (CASE, "identifier")];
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
                json!({"name": name, "definition": format!("The {name} of a permit."), "value_type": value_type})
            })
            .collect();
        let loaded = self
            .call(
                author(),
                "forms.load",
                json!({"document": {
                    "form_id": "PERMIT-1",
                    "revision": "2030-01",
                    "title": "Form PERMIT-1",
                    "source": {"url": "https://forms.example/PERMIT-1.pdf", "sha256": "7".repeat(64)},
                    "terms": {"kinds": ["person"], "roles": ["clerk"]},
                    "subjects": [{"id": "clerk", "kind": "person", "role": "clerk"}],
                    "fields": definitions,
                    "items": items,
                }}),
            )
            .await;
        assert_eq!(loaded["loaded"], true, "{loaded}");
    }

    /// The review type published, and one operation opened with two applicants and a clerk.
    async fn opened(&self) -> String {
        self.load_fields().await;
        self.call(author(), "operation.define", json!({"document": review()}))
            .await;
        self.open().await
    }

    async fn open(&self) -> String {
        let opened = self
            .call(
                office(),
                "operation.open",
                json!({
                    "type": "permit-review",
                    "bindings": {
                        "applicant": [person("a1"), person("a2")],
                        "clerk": person(CLERK),
                    }
                }),
            )
            .await;
        opened["operation_id"]
            .as_str()
            .expect("operation id")
            .to_owned()
    }

    /// Records the items and returns the sequence each key was given, in item order.
    async fn record(&self, operation: &str, items: Value) -> Vec<i64> {
        let reply = self
            .call(
                office(),
                "operation.record",
                json!({"operation": operation, "items": items}),
            )
            .await;
        reply["recorded"]
            .as_array()
            .unwrap_or_else(|| panic!("recorded: {reply}"))
            .iter()
            .map(|row| row["sequence"].as_i64().expect("sequence"))
            .collect()
    }

    async fn frontier(&self, operation: &str, as_of: &str) -> Value {
        self.call(
            office(),
            "operation.frontier",
            json!({"operation": operation, "as_of": as_of}),
        )
        .await
    }
}

fn review() -> Value {
    json!({"operation_types": [{
        "id": "permit-review",
        "version": 1,
        "slots": [{"name": "applicant", "repeats": true}, {"name": "clerk"}],
        "status_words": ["valid", "invalid", "rejected"],
        "checks": [{"name": "identity", "results": ["valid", "invalid"]}],
        "requirements": [
            {"name": "identified", "level": "hard", "resolved_by": "applicant", "per": "applicant",
             "holds": [{"check": {"name": "identity", "slot": "applicant", "result": "valid"}}]},
            // The field is written in another case and spacing than the loaded name, in the
            // term and in max_age; both read as the loaded name.
            {"name": "lien-clear", "level": "soft", "resolved_by": "clerk",
             "holds": [{"fact": {"field": "Lien  Status", "equals": "clear"}}],
             "max_age": {"LIEN status": "P30D"}},
            {"name": "unflagged", "level": "advisory", "resolved_by": "clerk",
             "holds": [{"fact": {"field": CASE, "present": false}}]}
        ],
        "reopens": {"rejected": ["review", "sign"]},
        "steps": [
            {"name": "search", "by": "clerk", "produces": [{"field": LIEN, "class": "read"}]},
            {"name": "sign", "by": "applicant"},
            {"name": "review", "by": "clerk"},
            {"name": "issue", "by": "clerk", "after": ["review"], "outcome": true}
        ]
    }]})
}

fn person(key: &str) -> Value {
    json!({"kind": "person", "key": key})
}

fn act(key: &str, step: &str, identity: Option<&str>, at: &str) -> Value {
    let mut item = json!({"kind": "act", "key": key, "step": step, "observed_at": at});
    if let Some(identity) = identity {
        item["identity"] = person(identity);
    }
    item
}

fn fact(key: &str, field: &str, value: &str, at: &str) -> Value {
    json!({"kind": "fact", "key": key, "field": field, "value": value, "observed_at": at})
}

fn observation(
    key: &str,
    word: &str,
    check: Option<&str>,
    identity: Option<&str>,
    at: &str,
) -> Value {
    let mut item = json!({"kind": "observation", "key": key, "word": word,
        "producer": "registry", "observed_at": at});
    if let Some(check) = check {
        item["check"] = json!(check);
    }
    if let Some(identity) = identity {
        item["identity"] = person(identity);
    }
    item
}

/// The items one requirement gave.
fn of<'a>(frontier: &'a Value, requirement: &str) -> Vec<&'a Value> {
    frontier["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["requirement"] == requirement)
        .collect()
}

fn step_view<'a>(frontier: &'a Value, step: &str) -> &'a Value {
    frontier["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .find(|row| row["step"] == step)
        .unwrap_or_else(|| panic!("step {step} in {frontier}"))
}

/// Before any result, each applicant's identity is unknown: the item is asked of the repeating
/// slot, names both applicants as candidates and the unit it is about, and says what it looks
/// for. The lien status is unknown too, asked of the one clerk. A `present: false` term on an
/// absent fact holds, so the third requirement gives nothing; recording the fact makes it unmet.
#[tokio::test]
async fn an_unknown_requirement_names_its_candidates_and_what_it_looks_for() {
    let store = Store::new();
    let operation = store.opened().await;
    let frontier = store.frontier(&operation, D1).await;

    let identified = of(&frontier, "identified");
    assert_eq!(identified.len(), 2, "{frontier}");
    for (item, key) in identified.iter().zip(["a1", "a2"]) {
        assert_eq!(item["kind"], "requirement_unknown", "{frontier}");
        assert_eq!(item["level"], "hard");
        assert_eq!(item["identity"], person(key));
        assert_eq!(item["supplier"], json!({"slot": "applicant"}));
        assert_eq!(item["candidates"], json!([person("a1"), person("a2")]));
        assert_eq!(
            item["looks_for"],
            json!([{"check": "identity", "about": {"slot": "applicant", "identity": person(key)}}])
        );
    }

    let lien = of(&frontier, "lien-clear");
    assert_eq!(lien.len(), 1, "{frontier}");
    assert_eq!(lien[0]["kind"], "requirement_unknown");
    assert_eq!(lien[0]["level"], "soft");
    assert_eq!(
        lien[0]["supplier"],
        json!({"slot": "clerk", "identity": person(CLERK)})
    );
    assert!(lien[0].get("candidates").is_none(), "{frontier}");
    assert!(lien[0].get("identity").is_none(), "not asked per a slot");
    assert_eq!(lien[0]["looks_for"], json!([{"field": LIEN}]));

    assert!(
        of(&frontier, "unflagged").is_empty(),
        "present:false on an absent fact holds, never unknown: {frontier}"
    );
    let sequences = store
        .record(&operation, json!([fact("case-1", CASE, "C-1", D1)]))
        .await;
    let flagged = store.frontier(&operation, D2).await;
    let unflagged = of(&flagged, "unflagged");
    assert_eq!(unflagged.len(), 1, "{flagged}");
    assert_eq!(unflagged[0]["kind"], "requirement_unmet");
    assert_eq!(unflagged[0]["level"], "advisory");
    assert_eq!(unflagged[0]["cites"], json!(sequences));
}

/// The latest result of a check governs: valid on day 1 and invalid on day 2 leaves the
/// requirement unmet from day 2, citing the second result, and met as of day 1. Unmet stays
/// unmet when the operation's outcome is done.
#[tokio::test]
async fn the_latest_result_of_a_check_governs_and_an_unmet_requirement_cites_it() {
    let store = Store::new();
    let operation = store.opened().await;
    let sequences = store
        .record(
            &operation,
            json!([
                observation("id-a1-1", "valid", Some("identity"), Some("a1"), D1),
                observation("id-a2-1", "valid", Some("identity"), Some("a2"), D1),
                observation("id-a1-2", "invalid", Some("identity"), Some("a1"), D2),
            ]),
        )
        .await;

    let early = store.frontier(&operation, "2030-01-01T12:00:00Z").await;
    assert!(of(&early, "identified").is_empty(), "{early}");

    let later = store.frontier(&operation, D3).await;
    let identified = of(&later, "identified");
    assert_eq!(identified.len(), 1, "{later}");
    assert_eq!(identified[0]["kind"], "requirement_unmet");
    assert_eq!(identified[0]["identity"], person("a1"));
    assert_eq!(identified[0]["cites"], json!([sequences[2]]));
    assert_eq!(identified[0]["supplier"], json!({"slot": "applicant"}));

    store
        .record(
            &operation,
            json!([
                act("sign-a1", "sign", Some("a1"), D2),
                act("sign-a2", "sign", Some("a2"), D2),
                act("review-1", "review", None, D2),
                act("issue-1", "issue", None, D2),
            ]),
        )
        .await;
    let issued = store.frontier(&operation, D3).await;
    assert_eq!(step_view(&issued, "issue")["status"], "done", "{issued}");
    assert_eq!(issued["complete"], true, "{issued}");
    let identified = of(&issued, "identified");
    assert_eq!(identified.len(), 1, "{issued}");
    assert_eq!(identified[0]["kind"], "requirement_unmet");
    assert_eq!(identified[0]["cites"], json!([sequences[2]]));
}

/// A fact older than its max_age is too old, judged apart from whether it holds: a clear
/// lien status read on day 1 is met for thirty days, too old alone after that, and names the
/// step that reads it again. A failing status is unmet while fresh and unmet and too old
/// later.
#[tokio::test]
async fn a_fact_past_its_max_age_is_stale_apart_from_whether_it_holds() {
    let store = Store::new();
    let operation = store.opened().await;
    let first = store
        .record(&operation, json!([fact("lien-1", LIEN, "clear", D1)]))
        .await;
    assert_eq!(first.len(), 1);

    let fresh = store.frontier(&operation, "2030-01-01T10:00:00Z").await;
    assert!(of(&fresh, "lien-clear").is_empty(), "{fresh}");
    let boundary = store.frontier(&operation, "2030-01-31T09:00:00Z").await;
    assert!(
        of(&boundary, "lien-clear").is_empty(),
        "exactly thirty days is not older than thirty days: {boundary}"
    );

    let old = store.frontier(&operation, "2030-02-01T09:00:00Z").await;
    let lien = of(&old, "lien-clear");
    assert_eq!(lien.len(), 1, "stale alone: {old}");
    assert_eq!(lien[0]["kind"], "fact_stale");
    assert_eq!(lien[0]["level"], "soft");
    assert_eq!(lien[0]["field"], LIEN);
    assert_eq!(lien[0]["observed_at"], "2030-01-01T09:00:00.000000Z");
    assert_eq!(lien[0]["max_age"], "P30D");
    assert_eq!(
        lien[0]["refreshed_by"],
        json!([{"step": "search", "by": "clerk"}])
    );
    assert_eq!(
        lien[0]["supplier"],
        json!({"slot": "clerk", "identity": person(CLERK)})
    );
    assert!(lien[0].get("about").is_none(), "about the operation");

    let second = store
        .record(&operation, json!([fact("lien-2", LIEN, "encumbered", D2)]))
        .await;
    let failing = store.frontier(&operation, D3).await;
    let lien = of(&failing, "lien-clear");
    assert_eq!(lien.len(), 1, "unmet alone while fresh: {failing}");
    assert_eq!(lien[0]["kind"], "requirement_unmet");
    assert_eq!(lien[0]["cites"], json!(second));

    let both = store.frontier(&operation, "2030-03-01T09:00:00Z").await;
    let kinds: Vec<&Value> = of(&both, "lien-clear")
        .iter()
        .map(|item| &item["kind"])
        .collect();
    assert_eq!(kinds, vec!["requirement_unmet", "fact_stale"], "{both}");
    assert_eq!(
        of(&both, "lien-clear")[1]["observed_at"],
        "2030-01-02T09:00:00.000000Z"
    );
}

/// A rejection voids the review done before it, which is owed again; the void act stays in the
/// step's history with the observation that voided it. A second review and a second rejection
/// void the second act by the second observation, and the first keeps its own.
#[tokio::test]
async fn a_rejection_voids_the_review_before_it_and_the_review_is_owed_again() {
    let store = Store::new();
    let operation = store.opened().await;
    let review_1 = store
        .record(&operation, json!([act("review-1", "review", None, D1)]))
        .await[0];
    let done = store.frontier(&operation, "2030-01-01T10:00:00Z").await;
    assert_eq!(step_view(&done, "review")["status"], "done", "{done}");
    assert!(step_view(&done, "review").get("void").is_none(), "{done}");

    let rejected_1 = store
        .record(
            &operation,
            json!([observation("rej-1", "rejected", None, None, D2)]),
        )
        .await[0];
    let reopened = store.frontier(&operation, "2030-01-02T10:00:00Z").await;
    let view = step_view(&reopened, "review");
    assert_eq!(view["status"], "owed", "{reopened}");
    assert_eq!(
        view["void"],
        json!([{"sequence": review_1, "voided_by": rejected_1}])
    );
    assert_eq!(step_view(&reopened, "issue")["status"], "blocked");

    let review_2 = store
        .record(&operation, json!([act("review-2", "review", None, D3)]))
        .await[0];
    let again = store.frontier(&operation, "2030-01-03T10:00:00Z").await;
    assert_eq!(step_view(&again, "review")["status"], "done", "{again}");
    let rejected_2 = store
        .record(
            &operation,
            json!([observation("rej-2", "rejected", None, None, D4)]),
        )
        .await[0];
    let twice = store.frontier(&operation, "2030-01-04T10:00:00Z").await;
    let view = step_view(&twice, "review");
    assert_eq!(view["status"], "owed", "{twice}");
    assert_eq!(
        view["void"],
        json!([
            {"sequence": review_1, "voided_by": rejected_1},
            {"sequence": review_2, "voided_by": rejected_2}
        ])
    );
}

/// An act and a rejection observed at the same time apply in the order they were recorded: the
/// act first is voided, the rejection first voids nothing.
#[tokio::test]
async fn records_observed_at_one_time_apply_in_the_order_they_were_recorded() {
    let store = Store::new();
    let first = store.opened().await;
    let second = store.open().await;
    let at = D1;
    let act_first = store
        .record(
            &first,
            json!([
                act("review-1", "review", None, at),
                observation("rej-1", "rejected", None, None, at)
            ]),
        )
        .await;
    let observation_first = store
        .record(
            &second,
            json!([
                observation("rej-1", "rejected", None, None, at),
                act("review-1", "review", None, at)
            ]),
        )
        .await;
    assert!(act_first[0] < act_first[1] && observation_first[0] < observation_first[1]);

    let voided = store.frontier(&first, D2).await;
    assert_eq!(step_view(&voided, "review")["status"], "owed", "{voided}");
    assert_eq!(
        step_view(&voided, "review")["void"],
        json!([{"sequence": act_first[0], "voided_by": act_first[1]}])
    );
    let standing = store.frontier(&second, D2).await;
    assert_eq!(
        step_view(&standing, "review")["status"],
        "done",
        "{standing}"
    );
    assert!(step_view(&standing, "review").get("void").is_none());
}

/// A rejection about one applicant voids that applicant's signature and the acts that name no
/// identity, and leaves the other applicant's signature standing.
#[tokio::test]
async fn a_rejection_about_one_identity_voids_only_that_identitys_acts() {
    let store = Store::new();
    let operation = store.opened().await;
    let sequences = store
        .record(
            &operation,
            json!([
                act("sign-a1", "sign", Some("a1"), D1),
                act("sign-a2", "sign", Some("a2"), D1),
                act("review-1", "review", None, D1),
                observation("rej-a1", "rejected", None, Some("a1"), D2),
            ]),
        )
        .await;
    let frontier = store.frontier(&operation, D3).await;
    let sign = step_view(&frontier, "sign");
    assert_eq!(sign["status"], "owed", "{frontier}");
    assert_eq!(
        sign["void"],
        json!([{"sequence": sequences[0], "voided_by": sequences[3], "identity": person("a1")}])
    );
    let owed: Vec<&Value> = frontier["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["kind"] == "act_owed" && item["step"] == "sign")
        .collect();
    assert_eq!(owed.len(), 1, "{frontier}");
    assert_eq!(owed[0]["identity"], person("a1"));
    assert_eq!(
        step_view(&frontier, "review")["void"],
        json!([{"sequence": sequences[2], "voided_by": sequences[3]}])
    );
}

/// An observation names a declared status word, a declared check and one of that check's
/// results, and carries its observed time.
#[tokio::test]
async fn an_observation_outside_the_types_words_and_checks_is_refused() {
    let store = Store::new();
    let operation = store.opened().await;
    for (item, code) in [
        (
            observation("o", "lapsed", None, None, D1),
            "unknown_status_word",
        ),
        (
            observation("o", "valid", Some("address"), None, D1),
            "unknown_check",
        ),
        (
            observation("o", "rejected", Some("identity"), None, D1),
            "unknown_check_result",
        ),
        (
            json!({"kind": "observation", "key": "o", "word": "valid", "producer": "registry"}),
            "an observation needs observed_at",
        ),
        (
            json!({"kind": "observation", "key": "o", "word": "valid", "observed_at": D1}),
            "producer must be a non-empty string",
        ),
        (
            json!({"kind": "observation", "key": "o", "word": "valid", "producer": "registry",
                "observed_at": D1, "text": 7}),
            "text must be a string",
        ),
    ] {
        let refused = store
            .refused(
                office(),
                "operation.record",
                json!({"operation": operation, "items": [item]}),
            )
            .await;
        assert!(
            refused.contains(code) && !refused.contains(&format!("{code}_")),
            "{code}: {refused}"
        );
    }
}

/// Every way a type's words, checks, requirements and reopenings can be wrong is refused at
/// publication, each by its own code.
#[tokio::test]
async fn a_type_whose_requirements_do_not_hold_together_is_refused() {
    let store = Store::new();
    store.load_fields().await;
    type Mutation = Box<dyn Fn(&mut Value)>;
    let cases: Vec<(&str, Mutation)> = vec![
        (
            "invalid_name",
            Box::new(|t| t["status_words"][0] = json!("")),
        ),
        (
            "unknown_status_word",
            Box::new(|t| t["checks"][0]["results"] = json!(["valid", "lapsed"])),
        ),
        (
            "unknown_check",
            Box::new(|t| {
                t["requirements"][0]["holds"] =
                    json!([{"check": {"name": "address", "slot": "applicant", "result": "valid"}}])
            }),
        ),
        (
            "unknown_check_result",
            Box::new(
                |t| t["requirements"][0]["holds"] = json!([{"check": {"name": "identity", "slot": "applicant", "result": "rejected"}}]),
            ),
        ),
        (
            "unknown_status_word",
            Box::new(|t| {
                t["requirements"][2]["holds"] = json!([{"observation": {"word": "lapsed"}}])
            }),
        ),
        (
            "invalid_term",
            Box::new(|t| {
                t["requirements"][0]["holds"] = json!([{"check": {"name": "identity",
                    "slot": "applicant", "result": "valid", "one_of": ["valid"]}}])
            }),
        ),
        (
            "invalid_term",
            Box::new(|t| t["requirements"][0]["holds"] = json!([[{"step": {"name": "review"}}]])),
        ),
        (
            "empty_premise",
            Box::new(|t| t["requirements"][0]["holds"] = json!([])),
        ),
        (
            "unknown_slot",
            Box::new(|t| t["requirements"][1]["resolved_by"] = json!("registrar")),
        ),
        (
            "per_not_repeating",
            Box::new(|t| t["requirements"][1]["per"] = json!("clerk")),
        ),
        (
            "bad_max_age",
            Box::new(|t| t["requirements"][1]["max_age"] = json!({LIEN: "P1M"})),
        ),
        (
            "bad_max_age",
            Box::new(|t| t["requirements"][1]["max_age"] = json!({CASE: "P30D"})),
        ),
        (
            "duplicate_requirement",
            Box::new(|t| t["requirements"][1]["name"] = json!("identified")),
        ),
        (
            "invalid_name",
            Box::new(|t| t["requirements"][1]["name"] = json!("lien/clear")),
        ),
        (
            "unknown_step",
            Box::new(|t| t["reopens"] = json!({"rejected": ["appeal"]})),
        ),
        (
            "unknown_status_word",
            Box::new(|t| t["reopens"] = json!({"lapsed": ["review"]})),
        ),
    ];
    for (code, mutate) in cases {
        let mut document = review();
        mutate(&mut document["operation_types"][0]);
        let refused = store
            .refused(author(), "operation.define", json!({"document": document}))
            .await;
        assert!(
            refused.contains(code) && !refused.contains(&format!("{code}_")),
            "{code}: {refused}"
        );
    }
    // The unmutated type publishes, so each refusal above is its mutation's.
    store
        .call(author(), "operation.define", json!({"document": review()}))
        .await;
}

/// A type that declares no status word, check, requirement or reopening is stored in the bytes
/// it had before a type could declare them, so its digest and its step types' digests stand.
#[tokio::test]
async fn a_type_without_requirements_keeps_the_digest_it_had_before_them() {
    let store = Store::new();
    let reply = store
        .call(
            author(),
            "operation.define",
            json!({"document": {
                "step_types": [{"id": "stamp", "version": 1, "by": "clerk"}],
                "operation_types": [{
                    "id": "plain",
                    "version": 1,
                    "slots": [{"name": "clerk"}],
                    "steps": [
                        {"name": "stamp", "step_type": {"id": "stamp", "version": 1}},
                        {"name": "issue", "by": "clerk", "after": ["stamp"], "outcome": true}
                    ]
                }]
            }}),
        )
        .await;
    let mut digests: Vec<Value> = reply["step_types_published"]
        .as_array()
        .unwrap_or_else(|| panic!("step types: {reply}"))
        .iter()
        .map(|row| json!([row["id"], row["digest"]]))
        .collect();
    digests.push(json!([
        reply["published"][0]["id"],
        reply["published"][0]["digest"]
    ]));
    // Read from the same document defined on the code before Amendment 3.
    assert_eq!(
        json!(digests),
        json!([
            [
                "stamp",
                "blake3:7beedbad2f617faf4621fc83ea37632e990c36408c24eb9380ee2668a575a590"
            ],
            [
                "plain",
                "blake3:f38b139148baa01f2d2e35407d03595825cadbc49b069aa68e4fe5bd76cb9abe"
            ]
        ]),
        "{reply}"
    );
}
