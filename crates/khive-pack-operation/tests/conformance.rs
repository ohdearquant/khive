//! Conformance's proposal-measure facade over real stored histories; no conform verb is registered.

use std::collections::BTreeMap;

use khive_pack_operation::OperationPack;
use khive_runtime::{
    KhiveRuntime, Namespace, NamespaceToken, PackRegistry, RequestIdentity, RuntimeConfig,
    RuntimeError, VerbRegistry, VerbRegistryBuilder,
};
use khive_storage::types::SqlStatement;
use khive_types::Pack;
use serde_json::{json, Value};

use khive_pack_forms as _;
use khive_pack_kg as _;

#[path = "conformance/history_probes.rs"]
mod history_probes;

const TYPES: &str = "conformance-types";
const D0: &str = "2001-01-01T00:00:00Z";
const D1: &str = "2001-01-02T00:00:00Z";
const D2: &str = "2001-01-03T00:00:00Z";
const D3: &str = "2001-01-04T00:00:00Z";
const D4: &str = "2001-01-05T00:00:00Z";

fn micros(time: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(time)
        .unwrap()
        .timestamp_micros()
}

fn person(key: &str) -> Value {
    json!({"kind":"person","key":key})
}

fn candidate(id: &str, steps: Value) -> Value {
    json!({"operation_types":[{"id":id,"version":1,
        "slots":[{"name":"office","kind":"person","role":"clerk"}],"steps":steps}]})
}

fn act(key: &str, act_type: &str, time: &str) -> Value {
    json!({"kind":"act","key":key,"act_type":act_type,"by":"office","observed_at":time})
}

fn fact(key: &str, field: &str, value: &str, time: &str) -> Value {
    json!({"kind":"fact","key":key,"field":field,"value":value,"observed_at":time})
}

fn departures<'a>(reply: &'a Value, kind: &str) -> Vec<&'a Value> {
    reply["departures"]
        .as_array()
        .expect("conformance departures")
        .iter()
        .filter(|row| row["kind"] == kind)
        .collect()
}

struct Store {
    runtime: KhiveRuntime,
    registry: VerbRegistry,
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
            actor_id: Some("reader".into()),
            ..RuntimeConfig::no_embeddings()
        })
        .unwrap();
        let mut builder = VerbRegistryBuilder::new();
        builder.with_actor_id(Some("reader".into()));
        PackRegistry::register_packs(&packs, runtime.clone(), &mut builder).unwrap();
        let registry = builder.build().unwrap();
        registry
            .apply_schema_plans_with_map(&Default::default(), runtime.backend())
            .unwrap();
        runtime.install_edge_rules(registry.all_edge_rules());
        let store = Self { runtime, registry };
        for namespace in ["local", TYPES] {
            let mut document = json!({
                "form_id":"MEASURE-FIELDS","revision":"r1","title":"Measure vocabulary",
                "source":{"url":"https://forms.example/measure.pdf","sha256":"1".repeat(64)},
                "terms":{"kinds":["person"],"roles":["clerk","applicant"]},
                "fields":[
                    {"name":"approval","definition":"The approval result.","value_type":"text"},
                    {"name":"paused","definition":"The review pause.","value_type":"text"},
                    {"name":"evidence","definition":"The evidence reference.","value_type":"text"}
                ],
                "items":[
                    {"label":"Approval","page":1,"order":1,"item_kind":"text","relation":"states","field":"approval"},
                    {"label":"Paused","page":1,"order":2,"item_kind":"text","relation":"states","field":"paused"},
                    {"label":"Evidence","page":1,"order":3,"item_kind":"text","relation":"states","field":"evidence"}
                ]
            });
            // The measure reads local plus TYPES. Duplicate field names in both would be
            // ambiguous to Forms; only the vocabulary terms are needed in TYPES here.
            if namespace == TYPES {
                document["fields"] = json!([]);
                document["items"] = json!([]);
            }
            store
                .call(
                    namespace,
                    "author",
                    "forms.load",
                    json!({"namespace":namespace,"document":document}),
                )
                .await;
        }
        for field in ["approval", "paused", "evidence"] {
            let loaded = store
                .call(
                    "local",
                    "reader",
                    "forms.neighbourhood",
                    json!({"node":field}),
                )
                .await;
            assert_eq!(loaded["node"]["type"], "field");
            assert_eq!(loaded["field"]["name"], field);
        }
        store
    }

    async fn call(&self, namespace: &str, actor: &str, verb: &str, params: Value) -> Value {
        self.registry
            .dispatch_with_identity(
                verb,
                params.clone(),
                Some(RequestIdentity {
                    namespace: namespace.to_owned(),
                    actor_id: Some(actor.to_owned()),
                    visible_namespaces: vec![TYPES.to_owned()],
                    ..Default::default()
                }),
            )
            .await
            .unwrap_or_else(|error| panic!("{verb} {params}: {error}"))
    }

    fn token(&self, primary: &str, visible: &[&str]) -> NamespaceToken {
        self.runtime
            .authorize_with_visibility(
                Namespace::parse(primary).unwrap(),
                visible
                    .iter()
                    .map(|name| Namespace::parse(name).unwrap())
                    .collect(),
            )
            .unwrap()
    }

    async fn open(&self) -> String {
        let opened = self
            .call(
                "local",
                "opener",
                "operation.open",
                json!({"observed_at":D0}),
            )
            .await;
        let id = opened["operation_id"].as_str().unwrap().to_owned();
        self.record(
            &id,
            "binder",
            json!([{"kind":"binding","key":"office","slot":"office",
            "identity":person("clerk-1"),"role":"clerk","observed_at":D0}]),
        )
        .await;
        id
    }

    async fn typed(&self, document: &Value) -> String {
        self.call(
            TYPES,
            "author",
            "operation.define",
            json!({"namespace":TYPES,"document":document}),
        )
        .await;
        self.call(
            "local",
            "opener",
            "operation.open",
            json!({
                "type":document["operation_types"][0]["id"],"type_namespace":TYPES,"observed_at":D0,
                "bindings":{"office":person("clerk-1")}
            }),
        )
        .await["operation_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn record(&self, operation: &str, actor: &str, items: Value) -> Value {
        self.call(
            "local",
            actor,
            "operation.record",
            json!({"operation":operation,"items":items}),
        )
        .await
    }

    async fn measure(&self, operation: &str, document: &Value, time: &str) -> Value {
        OperationPack::new(self.runtime.clone())
            .measure_conformance(
                operation,
                document,
                micros(time),
                &self.registry,
                &self.token("local", &[TYPES]),
            )
            .await
            .unwrap()
    }

    async fn rows(&self) -> BTreeMap<String, i64> {
        let mut reader = self.runtime.sql().reader().await.unwrap();
        let mut counts = BTreeMap::new();
        for table in [
            "operation_definitions",
            "operations",
            "operation_records",
            "operation_record_actors",
        ] {
            let row = reader
                .query_all(SqlStatement::new(
                    format!("SELECT COUNT(*) AS count FROM {table}"),
                    vec![],
                ))
                .await
                .unwrap();
            counts.insert(table.to_owned(), row[0].i64("count").unwrap());
        }
        counts
    }
}

#[tokio::test]
async fn historical_preconditions_and_held_actor_survive_later_repair() {
    let store = Store::new().await;
    let mut document = candidate(
        "proposed-review",
        json!([
            {"name":"prepare","by":"office"},
            {"name":"issue","by":"office","after":["prepare"],
                "requires":[{"field":"evidence","value_type":"text"}],"outcome":true}
        ]),
    );
    document["operation_types"][0]["rules"] = json!([{"step":"issue","action":"hold",
        "owner":"review-owner","citation":"review must release",
        "when":[[{"fact":{"field":"paused","equals":"yes"}}]]}]);
    let operation = store.open().await;
    let paused = store
        .record(
            &operation,
            "observer",
            json!([fact("paused", "paused", "yes", D1)]),
        )
        .await;
    let done = store
        .record(
            &operation,
            "different-recorder",
            json!([act("issued", "issue", D2)]),
        )
        .await;
    let historical = store.measure(&operation, &document, D2).await;
    let early = departures(&historical, "before_precondition");
    assert_eq!(early.len(), 1, "{historical}");
    assert_eq!(early[0]["step"], "issue");
    assert_eq!(early[0]["after"], json!(["prepare"]));
    assert!(early[0]["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["field"] == "evidence"));
    let held = departures(&historical, "done_while_held");
    assert_eq!(held.len(), 1, "{historical}");
    assert_eq!(held[0]["sequence"], done["recorded"][0]["sequence"]);
    assert_eq!(held[0]["recorded_by"], "different-recorder");
    assert_eq!(held[0]["observed_at_us"], micros(D2));
    assert_eq!(held[0]["rule"]["rule"], "review must release");
    assert_eq!(held[0]["rule"]["owner"], "review-owner");
    assert_eq!(
        held[0]["rule"]["records"],
        json!([paused["recorded"][0]["sequence"]])
    );
    store
        .record(
            &operation,
            "repairer",
            json!([
                fact("released", "paused", "no", D3),
                fact("evidence", "evidence", "provided", D3),
                act("prepared", "prepare", D3)
            ]),
        )
        .await;
    let repaired = store.measure(&operation, &document, D4).await;
    assert_eq!(departures(&repaired, "done_while_held"), held);
    assert_eq!(departures(&repaired, "before_precondition"), early);
    assert!(
        departures(&repaired, "required_step_missing").is_empty(),
        "{repaired}"
    );
    assert_eq!(store.measure(&operation, &document, D2).await, historical);
}

#[tokio::test]
async fn requirement_unmet_when_done_uses_the_fact_at_that_act() {
    let store = Store::new().await;
    let mut document = candidate(
        "proposed-approval",
        json!([{"name":"issue","by":"office","outcome":true}]),
    );
    document["operation_types"][0]["requirements"] = json!([{"name":"approved","level":"hard",
        "resolved_by":"office","holds":[{"fact":{"field":"approval","equals":"yes"}}]}]);
    document["operation_types"][0]["rules"] = json!([{"step":"issue","action":"require",
        "requirement":"approved","citation":"approval required"}]);
    let operation = store.open().await;
    let rejected = store
        .record(
            &operation,
            "observer",
            json!([fact("rejected", "approval", "no", D1)]),
        )
        .await;
    let done = store
        .record(&operation, "recorder", json!([act("issued", "issue", D2)]))
        .await;
    store
        .record(
            &operation,
            "observer",
            json!([fact("approved", "approval", "yes", D3)]),
        )
        .await;
    let reply = store.measure(&operation, &document, D4).await;
    let unmet = departures(&reply, "requirement_unmet_when_done");
    assert_eq!(unmet.len(), 1, "{reply}");
    assert_eq!(unmet[0]["sequence"], done["recorded"][0]["sequence"]);
    assert_eq!(unmet[0]["requirement"]["requirement"], "approved");
    assert!(unmet[0]["requirement"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["kind"] == "requirement_unmet"
            && item["cites"] == json!([rejected["recorded"][0]["sequence"]])));
    let control = store.open().await;
    store
        .record(
            &control,
            "recorder",
            json!([
                fact("approved-first", "approval", "yes", D1),
                act("issued-after", "issue", D2)
            ]),
        )
        .await;
    assert_eq!(
        store.measure(&control, &document, D4).await["departures"],
        json!([])
    );
}

#[tokio::test]
async fn final_missing_units_accept_own_and_inferred_completion_but_keep_other_identities() {
    let store = Store::new().await;
    let document = json!({"operation_types":[{"id":"proposed-filing","version":1,
        "slots":[{"name":"office","kind":"person","role":"clerk"},
            {"name":"signer","kind":"person","role":"applicant","repeats":true}],
        "steps":[{"name":"request","by":"office"},{"name":"sign","by":"signer","after":["request"]},
            {"name":"issue","by":"office","after":["sign"],"outcome":true}]}]});
    let operation = store.open().await;
    store.record(&operation,"binder",json!([
        {"kind":"binding","key":"a","slot":"signer","identity":person("a"),"role":"applicant","observed_at":D0},
        {"kind":"binding","key":"b","slot":"signer","identity":person("b"),"role":"applicant","observed_at":D0}
    ])).await;
    let empty = store.measure(&operation, &document, D1).await;
    assert_eq!(
        departures(&empty, "required_step_missing").len(),
        4,
        "{empty}"
    );
    store
        .record(
            &operation,
            "signer-a",
            json!([{"kind":"act","key":"sign-a","act_type":"sign",
        "by":"signer","identity":person("a"),"observed_at":D2}]),
        )
        .await;
    let partly = store.measure(&operation, &document, D2).await;
    let missing = departures(&partly, "required_step_missing");
    assert_eq!(missing.len(), 2, "{partly}");
    assert!(missing
        .iter()
        .any(|row| row["step"] == "sign" && row["identity"] == person("b")));
    assert!(missing.iter().any(|row| row["step"] == "issue"));
    assert!(missing.iter().all(|row| row.get("sequence").is_none()));
    store
        .record(&operation, "issuer", json!([act("issue-all", "issue", D3)]))
        .await;
    assert!(departures(
        &store.measure(&operation, &document, D4).await,
        "required_step_missing"
    )
    .is_empty());
    let recorded = store
        .call(
            "local",
            "reader",
            "operation.export_records",
            json!({"ids":[operation]}),
        )
        .await;
    let acts: Vec<_> = recorded["operations"][0]["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "act")
        .collect();
    assert_eq!(
        acts.len(),
        2,
        "inference must never fabricate stored acts: {recorded}"
    );
}

#[tokio::test]
async fn candidate_replaces_stored_type_placement_and_reports_removed_explicit_steps() {
    let store = Store::new().await;
    let published = candidate(
        "published",
        json!([{"name":"old-step","act":"review","by":"office","outcome":true}]),
    );
    let operation = store.typed(&published).await;
    let placed = store
        .record(&operation, "reviewer", json!([act("review", "review", D1)]))
        .await;
    assert_eq!(placed["recorded"][0]["steps"], json!(["old-step"]));
    let proposed = candidate(
        "unpublished",
        json!([{"name":"new-step","act":"review","by":"office","outcome":true}]),
    );
    assert_eq!(
        store.measure(&operation, &proposed, D1).await["departures"],
        json!([])
    );
    let explicit = store
        .record(
            &operation,
            "explicit-recorder",
            json!([{"kind":"act","key":"direct",
        "step":"old-step","observed_at":D2}]),
        )
        .await;
    let reply = store.measure(&operation, &proposed, D3).await;
    let unplaced = departures(&reply, "unplaced_act");
    assert_eq!(unplaced.len(), 1, "{reply}");
    assert_eq!(unplaced[0]["sequence"], explicit["recorded"][0]["sequence"]);
    assert_eq!(unplaced[0]["recorded_by"], "explicit-recorder");
    assert!(
        departures(&reply, "required_step_missing").is_empty(),
        "{reply}"
    );
}

#[tokio::test]
async fn facade_reads_only_visible_operations_and_never_publishes_the_candidate() {
    let store = Store::new().await;
    let operation = store.open().await;
    let mut document = candidate(
        "never-published",
        json!([{"name":"issue","by":"office","outcome":true}]),
    );
    // No Forms vocabulary in the other primary namespace: this candidate deliberately names no terms.
    document["operation_types"][0]["slots"] = json!([{"name":"office"}]);
    let before = store.rows().await;
    let reply = store.measure(&operation, &document, D1).await;
    assert_eq!(departures(&reply, "required_step_missing").len(), 1);
    assert_eq!(store.measure(&operation, &document, D1).await, reply);
    let pack = OperationPack::new(store.runtime.clone());
    let denied = pack
        .measure_conformance(
            &operation,
            &document,
            micros(D1),
            &store.registry,
            &store.token("other", &[]),
        )
        .await
        .unwrap_err();
    assert!(matches!(denied, RuntimeError::NotFound(_)), "{denied}");
    let visible = pack
        .measure_conformance(
            &operation,
            &document,
            micros(D1),
            &store.registry,
            &store.token("other", &["local"]),
        )
        .await
        .unwrap();
    assert_eq!(visible, reply);
    let mut invalid = document.clone();
    invalid["operation_types"]
        .as_array_mut()
        .unwrap()
        .push(document["operation_types"][0].clone());
    assert!(pack
        .measure_conformance(
            &operation,
            &invalid,
            micros(D1),
            &store.registry,
            &store.token("local", &[TYPES])
        )
        .await
        .is_err());
    assert_eq!(
        store.rows().await,
        before,
        "measurement may not publish a type or append records"
    );
}

#[tokio::test]
async fn a_document_hold_blocks_frontier_but_creates_no_conformance_departure() {
    let store = Store::new().await;
    for namespace in ["local", TYPES] {
        for document in [
            json!({"form_id":"CERT","revision":"r1","title":"Certificate",
                "source":{"url":"https://forms.example/cert.pdf","sha256":"2".repeat(64)},
                "document_type":{"id":"certificate","name":"Certificate","origin":"applicant"},
                "fields":[{"name":"reference","definition":"The certificate reference.","value_type":"text"}],
                "items":[{"label":"Reference","page":1,"order":1,"item_kind":"text","relation":"states","field":"reference"}]}),
            json!({"form_id":"APPLICATION","revision":"r1","title":"Application",
                "source":{"url":"https://forms.example/app.pdf","sha256":"3".repeat(64)},
                "document_type":{"id":"application","name":"Application","origin":"applicant"},
                "items":[{"label":"Certificate","page":1,"order":1,"item_kind":"attachment",
                    "relation":"requires","filled_by":"clerk","document_type":"certificate","necessity":"required"}]}),
        ] {
            store
                .call(
                    namespace,
                    "author",
                    "forms.load",
                    json!({"namespace":namespace,"document":document}),
                )
                .await;
        }
    }
    let document = candidate(
        "submission",
        json!([{"name":"submit","by":"office",
        "document_type":"application","documents_required":true,"outcome":true}]),
    );
    let operation = store.typed(&document).await;
    let before = store
        .call(
            "local",
            "reader",
            "operation.frontier",
            json!({"operation":operation,"as_of":D1}),
        )
        .await;
    assert!(
        before["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "act_blocked"
                && item["step"] == "submit"
                && item["documents_unmet"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())),
        "{before}"
    );
    store
        .record(
            &operation,
            "submitter",
            json!([{"kind":"act","key":"submit","step":"submit","observed_at":D2}]),
        )
        .await;
    assert_eq!(
        store.measure(&operation, &document, D3).await["departures"],
        json!([])
    );
}

#[tokio::test]
async fn candidate_variant_uses_the_read_cut_but_preconditions_use_the_act_prefix() {
    let store = Store::new().await;
    let mut document = candidate(
        "variant-proposal",
        json!([
            {"name":"prepare","by":"office"},
            {"name":"local","act":"review-town","by":"office","after":["prepare"]},
            {"name":"regional","act":"review-county","by":"office","after":["prepare"]},
            {"name":"issue","by":"office","after":["local","regional"],"outcome":true}
        ]),
    );
    document["operation_types"][0]["variants"] = json!([
        {"name":"town","when":[{"fact":{"field":"approval","equals":"yes"}}],"steps":["local"]},
        {"name":"county","when":[],"steps":["regional"]}
    ]);
    let operation = store.open().await;
    let done = store
        .record(
            &operation,
            "reviewer",
            json!([act("reviewed", "review-town", D1)]),
        )
        .await;
    let before = store.measure(&operation, &document, D1).await;
    assert_eq!(departures(&before, "unplaced_act").len(), 1, "{before}");
    store
        .record(
            &operation,
            "observer",
            json!([fact("select-town", "approval", "yes", D2)]),
        )
        .await;
    let selected = store.measure(&operation, &document, D3).await;
    assert!(
        departures(&selected, "unplaced_act").is_empty(),
        "{selected}"
    );
    let early = departures(&selected, "before_precondition");
    assert_eq!(early.len(), 1, "{selected}");
    assert_eq!(early[0]["step"], "local");
    assert_eq!(early[0]["sequence"], done["recorded"][0]["sequence"]);
    assert_eq!(early[0]["after"], json!(["prepare"]));
    assert_eq!(store.measure(&operation, &document, D1).await, before);
}

#[tokio::test]
async fn only_actual_acts_on_skipped_or_nonactivated_steps_are_measured_against_holds() {
    let store = Store::new().await;
    let mut document = candidate(
        "eligibility",
        json!([
            {"name":"skipped","by":"office"},{"name":"dormant","by":"office"},
            {"name":"optional","by":"delegate"},{"name":"issue","by":"office","outcome":true}
        ]),
    );
    document["operation_types"][0]["slots"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"delegate","required":false}));
    document["operation_types"][0]["rules"] = json!([
        {"step":"skipped","action":"hold","owner":"reviewer","when":[[{"fact":{"field":"paused","present":false}}]]},
        {"step":"skipped","action":"skip","when":[[{"fact":{"field":"paused","present":false}}]]},
        {"step":"dormant","action":"hold","owner":"reviewer","when":[[{"fact":{"field":"paused","present":false}}]]},
        {"step":"dormant","action":"activate","when":[[{"fact":{"field":"approval","present":true}}]]},
        {"step":"optional","action":"hold","owner":"reviewer","when":[[{"fact":{"field":"paused","present":false}}]]}
    ]);
    let operation = store.typed(&document).await;
    let recorded = store
        .record(
            &operation,
            "recorder",
            json!([
                {"kind":"act","key":"skip-act","step":"skipped","observed_at":D1},
                {"kind":"act","key":"dormant-act","step":"dormant","observed_at":D1}
            ]),
        )
        .await;
    let reply = store.measure(&operation, &document, D2).await;
    let missing = departures(&reply, "required_step_missing");
    assert_eq!(missing.len(), 1, "{reply}");
    assert_eq!(
        missing[0],
        &json!({"kind":"required_step_missing","step":"issue","identity":person("clerk-1")})
    );
    let held = departures(&reply, "done_while_held");
    assert_eq!(held.len(), 2, "{reply}");
    for (index, step) in ["skipped", "dormant"].into_iter().enumerate() {
        let item = held.iter().find(|item| item["step"] == step).unwrap();
        assert_eq!(item["sequence"], recorded["recorded"][index]["sequence"]);
        assert_eq!(item["rule"]["owner"], "reviewer");
    }
    assert_eq!(reply["departures"].as_array().unwrap().len(), 3, "{reply}");
    store
        .record(
            &operation,
            "recorder",
            json!([{"kind":"act","key":"issue","step":"issue","observed_at":D3}]),
        )
        .await;
    let completed = store.measure(&operation, &document, D4).await;
    assert_eq!(departures(&completed, "done_while_held"), held);
    assert_eq!(
        completed["departures"].as_array().unwrap().len(),
        2,
        "{completed}"
    );
}

#[tokio::test]
async fn an_act_while_held_reports_every_applicable_unmet_requirement() {
    let store = Store::new().await;
    let mut document = candidate(
        "all-requirements",
        json!([{"name":"issue","by":"office","outcome":true}]),
    );
    document["operation_types"][0]["requirements"] = json!([
        {"name":"approved","level":"hard","resolved_by":"office","holds":[{"fact":{"field":"approval","equals":"yes"}}]},
        {"name":"documented","level":"soft","resolved_by":"office","holds":[{"fact":{"field":"evidence","equals":"yes"}}]}
    ]);
    document["operation_types"][0]["rules"] = json!([
        {"step":"issue","action":"hold","owner":"reviewer","citation":"human review","when":[[{"fact":{"field":"paused","equals":"yes"}}]]},
        {"step":"issue","action":"require","requirement":"approved","citation":"approval required"},
        {"step":"issue","action":"require","requirement":"approved","citation":"later duplicate approval rule"},
        {"step":"issue","action":"require","requirement":"documented","citation":"evidence required"}
    ]);
    let operation = store.open().await;
    store
        .record(
            &operation,
            "observer",
            json!([
                fact("pause", "paused", "yes", D1),
                fact("no-approval", "approval", "no", D1),
                fact("no-evidence", "evidence", "no", D1)
            ]),
        )
        .await;
    let done = store
        .record(&operation, "recorder", json!([act("issue", "issue", D2)]))
        .await;
    let reply = store.measure(&operation, &document, D3).await;
    assert_eq!(departures(&reply, "done_while_held").len(), 1, "{reply}");
    let unmet = departures(&reply, "requirement_unmet_when_done");
    let names: Vec<_> = unmet
        .iter()
        .map(|row| row["requirement"]["requirement"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["approved", "documented"], "{reply}");
    assert_eq!(unmet[0]["requirement"]["rule"], "approval required");
    assert!(unmet
        .iter()
        .all(|row| row["sequence"] == done["recorded"][0]["sequence"]));
    assert!(
        departures(&reply, "required_step_missing").is_empty(),
        "{reply}"
    );
}

#[tokio::test]
async fn an_imported_legacy_held_act_names_an_explicit_null_recorded_by() {
    let source = Store::new().await;
    let mut document = candidate(
        "legacy-held",
        json!([{"name":"issue","by":"office","outcome":true}]),
    );
    document["operation_types"][0]["rules"] = json!([{
        "step":"issue","action":"hold","owner":"reviewer","citation":"legacy review",
        "when":[[{"fact":{"field":"paused","equals":"yes"}}]]
    }]);
    let operation = source.open().await;
    source
        .record(
            &operation,
            "observer",
            json!([fact("paused", "paused", "yes", D1)]),
        )
        .await;
    let done = source
        .record(
            &operation,
            "original-recorder",
            json!([act("issued", "issue", D2)]),
        )
        .await;
    let mut exported = source
        .call(
            "local",
            "reader",
            "operation.export_records",
            json!({"ids":[operation]}),
        )
        .await;
    let held = exported["operations"][0]["records"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["caller_key"] == "issued")
        .unwrap();
    let digest = held["payload_digest"].clone();
    // Attribution is outside the payload and its digest. Importing null exercises a real
    // no-sidecar legacy record without deleting or changing any append-only table row.
    held["recorded_by"] = Value::Null;
    let destination = Store::new().await;
    destination
        .call(
            "local",
            "importer",
            "operation.import_records",
            json!({"document":exported}),
        )
        .await;
    let roundtrip = destination
        .call(
            "local",
            "reader",
            "operation.export_records",
            json!({"ids":[operation]}),
        )
        .await;
    let imported = roundtrip["operations"][0]["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["caller_key"] == "issued")
        .unwrap();
    assert_eq!(imported.get("recorded_by"), Some(&Value::Null));
    assert_eq!(imported["payload_digest"], digest);
    let reply = destination.measure(&operation, &document, D3).await;
    let departures = departures(&reply, "done_while_held");
    assert_eq!(departures.len(), 1, "{reply}");
    assert_eq!(departures[0]["sequence"], done["recorded"][0]["sequence"]);
    assert_eq!(
        departures[0].get("recorded_by"),
        Some(&Value::Null),
        "the field must be present: {reply}"
    );
    assert_eq!(departures[0]["rule"]["rule"], "legacy review");
}

#[tokio::test]
async fn the_applying_record_limit_is_exact_and_respects_the_observed_cut() {
    let store = Store::new().await;
    let operation = store.open().await; // Exactly one applying binding record.
    let document = candidate(
        "bounded-measure",
        json!([{"name":"issue","by":"office","outcome":true}]),
    );
    let facts: Vec<_> = (0..4095)
        .map(|index| {
            fact(
                &format!("limit-{index}"),
                "approval",
                &index.to_string(),
                D1,
            )
        })
        .collect();
    for batch in facts.chunks(1000) {
        store.record(&operation, "observer", json!(batch)).await;
    }
    let before = store.rows().await;
    assert_eq!(before["operation_records"], 4096);
    let boundary = store.measure(&operation, &document, D1).await;
    assert_eq!(departures(&boundary, "required_step_missing").len(), 1);
    assert_eq!(store.rows().await, before);
    store
        .record(
            &operation,
            "observer",
            json!([fact("over-limit", "approval", "later", D2)]),
        )
        .await;
    let after_append = store.rows().await;
    assert_eq!(after_append["operation_records"], 4097);
    assert_eq!(
        store.measure(&operation, &document, D1).await,
        boundary,
        "a later record outside the read cut must not spend the applying-record budget"
    );
    let error = OperationPack::new(store.runtime.clone())
        .measure_conformance(
            &operation,
            &document,
            micros(D2),
            &store.registry,
            &store.token("local", &[TYPES]),
        )
        .await
        .expect_err("4097 applying records must refuse without a partial measure");
    assert!(matches!(error, RuntimeError::InvalidInput(_)), "{error}");
    assert!(
        error
            .to_string()
            .contains("conformance record limit exceeded"),
        "{error}"
    );
    assert_eq!(store.rows().await, after_append);
}

#[tokio::test]
async fn sent_back_voids_only_the_named_act_and_keeps_its_historical_departure() {
    let store = Store::new().await;
    store
        .call(
            "local",
            "author",
            "operation.define",
            json!({"namespace":"local","document":{
                "word_list":{"version":1,"words":[{"word":"returned","means":"sent_back"}]}
            }}),
        )
        .await;
    let mut document = candidate(
        "returned-proposal",
        json!([{"name":"issue","by":"office","outcome":true}]),
    );
    // The candidate has no reopening words. Only the actual untyped observation's explicit
    // caller keys can void this act; neither candidate words nor all acts of its type may do so.
    document["operation_types"][0]["rules"] = json!([{
        "step":"issue","action":"hold","owner":"reviewer","citation":"review hold",
        "when":[[{"fact":{"field":"paused","equals":"yes"}}]]
    }]);
    let operation = store.open().await;
    store
        .record(
            &operation,
            "observer",
            json!([fact("paused", "paused", "yes", D1)]),
        )
        .await;
    let first = store
        .record(
            &operation,
            "first-recorder",
            json!([act("act-A", "issue", D2)]),
        )
        .await;
    let complete = store.measure(&operation, &document, D2).await;
    assert!(departures(&complete, "required_step_missing").is_empty());
    store
        .record(
            &operation,
            "reviewer",
            json!([{
                "kind":"observation","key":"return-A","word":"returned","producer":"reviewer",
                "about":["act-A"],"observed_at":D3
            }]),
        )
        .await;
    let returned = store.measure(&operation, &document, D3).await;
    assert_eq!(
        departures(&returned, "required_step_missing").len(),
        1,
        "{returned}"
    );
    let historical = departures(&returned, "done_while_held");
    assert_eq!(historical.len(), 1, "{returned}");
    assert_eq!(historical[0]["sequence"], first["recorded"][0]["sequence"]);
    store
        .record(
            &operation,
            "second-recorder",
            json!([
                fact("released", "paused", "no", D4),
                act("act-B", "issue", D4)
            ]),
        )
        .await;
    let redone = store.measure(&operation, &document, D4).await;
    assert!(
        departures(&redone, "required_step_missing").is_empty(),
        "{redone}"
    );
    assert_eq!(departures(&redone, "done_while_held"), historical);
    assert_eq!(store.measure(&operation, &document, D2).await, complete);

    // Explicit about keys identify records before observed ordering. The return is recorded
    // after A but observed earlier; once both are in the cut A is returned, never every issue.
    let backdated = store.open().await;
    store
        .record(
            &backdated,
            "observer",
            json!([fact("pause", "paused", "yes", D0)]),
        )
        .await;
    let original = store
        .record(
            &backdated,
            "first-recorder",
            json!([act("same-type-A", "issue", D2)]),
        )
        .await;
    store
        .record(
            &backdated,
            "reviewer",
            json!([{
                "kind":"observation","key":"earlier-return","word":"returned","producer":"reviewer",
                "about":["same-type-A"],"observed_at":D1
            }]),
        )
        .await;
    let before_act = store.measure(&backdated, &document, D1).await;
    assert!(departures(&before_act, "done_while_held").is_empty());
    let after_act = store.measure(&backdated, &document, D2).await;
    assert_eq!(
        departures(&after_act, "required_step_missing").len(),
        1,
        "{after_act}"
    );
    let held = departures(&after_act, "done_while_held");
    assert_eq!(held.len(), 1, "{after_act}");
    assert_eq!(held[0]["sequence"], original["recorded"][0]["sequence"]);
    store
        .record(
            &backdated,
            "second-recorder",
            json!([
                fact("release", "paused", "no", D3),
                act("same-type-B", "issue", D3)
            ]),
        )
        .await;
    let replaced = store.measure(&backdated, &document, D4).await;
    assert!(
        departures(&replaced, "required_step_missing").is_empty(),
        "{replaced}"
    );
    assert_eq!(departures(&replaced, "done_while_held"), held);
}
